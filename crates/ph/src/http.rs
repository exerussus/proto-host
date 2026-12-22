//! Минимальный HTTP/1.1 поверх любого потока: TCP, TLS или stdin/stdout ssh. Один запрос на соединение
//! (`Connection: close`). Ответ читается по Content-Length, по чанкам или до конца потока.

use crate::error::{PhError, Result};
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;

pub enum Body {
    Empty,
    Bytes { data: Vec<u8>, content_type: &'static str },
    File { path: PathBuf, content_type: &'static str },
}

impl Body {
    pub fn json(value: &impl serde::Serialize) -> Body {
        Body::Bytes { data: serde_json::to_vec(value).unwrap_or_default(), content_type: "application/json" }
    }

    fn len(&self) -> io::Result<Option<u64>> {
        Ok(match self {
            Body::Empty => None,
            Body::Bytes { data, .. } => Some(data.len() as u64),
            Body::File { path, .. } => Some(std::fs::metadata(path)?.len()),
        })
    }

    fn content_type(&self) -> Option<&'static str> {
        match self {
            Body::Empty => None,
            Body::Bytes { content_type, .. } | Body::File { content_type, .. } => Some(content_type),
        }
    }
}

pub struct Request {
    pub method: &'static str,
    /// Путь с ведущим `/` и, если нужно, строкой запроса.
    pub path: String,
    pub body: Body,
    /// Значение `Authorization: Bearer …`.
    pub bearer: Option<String>,
}

impl Request {
    pub fn new(method: &'static str, path: impl Into<String>) -> Request {
        Request { method, path: path.into(), body: Body::Empty, bearer: None }
    }

    pub fn body(mut self, body: Body) -> Request {
        self.body = body;
        self
    }
}

/// Что сорвало отправку.
#[derive(Debug)]
pub enum SendError {
    /// Свой файл не открылся или не читается: сервер тут ни при чём, и ждать его ответа незачем.
    File(io::Error),
    /// Соединение: сервер мог отказать, не дочитав тело, — тогда важен его ответ.
    Net(io::Error),
}

/// Заголовок запроса и тело — в поток.
pub fn write_request(w: &mut dyn Write, req: &Request, host: &str) -> std::result::Result<(), SendError> {
    use SendError::{File, Net};
    let named =
        |path: &std::path::Path, e: io::Error| File(io::Error::new(e.kind(), format!("{}: {e}", path.display())));
    // файл открывается до первого байта запроса
    let mut file = match &req.body {
        Body::File { path, .. } => Some((path, std::fs::File::open(path).map_err(|e| named(path, e))?)),
        _ => None,
    };
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ph/{}\r\nAccept: */*\r\nConnection: close\r\n",
        req.method,
        req.path,
        host,
        env!("CARGO_PKG_VERSION")
    );
    if let Some(key) = &req.bearer {
        head.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    match req.body.len().map_err(File)? {
        Some(n) => {
            head.push_str(&format!("Content-Length: {n}\r\n"));
            if let Some(ct) = req.body.content_type() {
                head.push_str(&format!("Content-Type: {ct}\r\n"));
            }
        }
        None if matches!(req.method, "POST" | "PUT" | "PATCH") => head.push_str("Content-Length: 0\r\n"),
        None => {}
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes()).map_err(Net)?;
    match &req.body {
        Body::Empty => {}
        Body::Bytes { data, .. } => w.write_all(data).map_err(Net)?,
        Body::File { .. } => {
            let mut buf = vec![0u8; 64 * 1024];
            while let Some((path, f)) = &mut file {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => w.write_all(&buf[..n]).map_err(Net)?,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(named(path, e)),
                }
            }
        }
    }
    w.flush().map_err(Net)
}

pub struct Response {
    pub status: u16,
    pub body: Box<dyn Read + Send>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn bytes(mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.body.read_to_end(&mut out).map_err(|e| PhError::new(format!("обрыв ответа сервера: {e}")))?;
        Ok(out)
    }
}

const MAX_HEAD: usize = 64 * 1024;

/// Читает статус и заголовки; тело остаётся в `r` и оборачивается по способу передачи.
pub fn read_response<R: BufRead + Send + 'static>(mut r: R, method: &str) -> io::Result<Response> {
    let mut total = 0usize;
    let mut line = String::new();
    let status_line = read_line(&mut r, &mut line, &mut total)?;
    if status_line.is_empty() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "сервер закрыл соединение без ответа"));
    }
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let status = parts.next().and_then(|s| s.parse::<u16>().ok());
    let status = match (version.starts_with("HTTP/1."), status) {
        (true, Some(s)) => s,
        _ => return Err(bad(format!("это не HTTP-ответ: «{}»", truncate(&status_line, 120)))),
    };

    let mut content_length: Option<u64> = None;
    let mut chunked = false;
    loop {
        let h = read_line(&mut r, &mut line, &mut total)?;
        if line.is_empty() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ответ оборвался посреди заголовков"));
        }
        if h.is_empty() {
            break;
        }
        let Some((name, value)) = h.split_once(':') else { continue };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => {
                content_length = Some(value.parse().map_err(|_| bad(format!("неверный Content-Length «{value}»")))?)
            }
            "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }

    let no_body = method == "HEAD" || status == 204 || status == 304 || (100..200).contains(&status);
    let body: Box<dyn Read + Send> = if no_body {
        Box::new(io::empty())
    } else if chunked {
        Box::new(Chunked { inner: r, left: 0, done: false })
    } else if let Some(n) = content_length {
        Box::new(Exact { inner: r.take(n), expected: n, got: 0 })
    } else {
        Box::new(ToEof(r))
    };
    Ok(Response { status, body })
}

/// Строка без `\r\n`; пустая — конец заголовков (или конец потока).
fn read_line<R: BufRead>(r: &mut R, buf: &mut String, total: &mut usize) -> io::Result<String> {
    buf.clear();
    let n = r.read_line(buf)?;
    *total += n;
    if *total > MAX_HEAD {
        return Err(bad("слишком длинные заголовки ответа".into()));
    }
    Ok(buf.trim_end_matches(['\r', '\n']).to_string())
}

fn bad(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Тело по Content-Length: если поток кончился раньше — ошибка, а не тихо обрезанный файл.
struct Exact<R> {
    inner: io::Take<R>,
    expected: u64,
    got: u64,
}

impl<R: Read> Read for Exact<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.got += n as u64;
        if n == 0 && !buf.is_empty() && self.got < self.expected {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("ответ оборвался: {} из {} байт", self.got, self.expected),
            ));
        }
        Ok(n)
    }
}

/// До конца потока; TLS без close_notify считается нормальным концом.
struct ToEof<R>(R);

impl<R: Read> Read for ToEof<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            other => other,
        }
    }
}

struct Chunked<R> {
    inner: R,
    left: u64,
    done: bool,
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            if self.inner.read_line(&mut line)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ответ оборвался посреди чанков"));
            }
            let size = line.trim().split(';').next().unwrap_or("").trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| bad(format!("неверный размер чанка «{size}»")))?;
            if size == 0 {
                // хвостовые заголовки до пустой строки
                loop {
                    line.clear();
                    if self.inner.read_line(&mut line)? == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                self.done = true;
                return Ok(0);
            }
            self.left = size;
        }
        let want = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ответ оборвался посреди чанка"));
        }
        self.left -= n as u64;
        if self.left == 0 {
            let mut crlf = [0u8; 2];
            self.inner.read_exact(&mut crlf)?;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse(raw: &'static [u8]) -> Response {
        read_response(Cursor::new(raw), "GET").unwrap()
    }

    #[test]
    fn content_length() {
        let r = parse(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}tail");
        assert_eq!(r.status, 200);
        assert_eq!(r.bytes().unwrap(), b"{}");
    }

    #[test]
    fn chunked() {
        let r = parse(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;x=y\r\n world\r\n0\r\nX-T: 1\r\n\r\n");
        assert_eq!(r.bytes().unwrap(), b"hello world");
    }

    #[test]
    fn to_eof() {
        let r = parse(b"HTTP/1.0 401 Unauthorized\r\n\r\nnope");
        assert_eq!(r.status, 401);
        assert_eq!(r.bytes().unwrap(), b"nope");
    }

    #[test]
    fn short_body_is_error() {
        let r = parse(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
        assert!(r.bytes().is_err());
    }

    #[test]
    fn garbage_is_error() {
        assert!(read_response(Cursor::new(&b"SSH-2.0-OpenSSH\r\n"[..]), "GET").is_err());
        assert!(read_response(Cursor::new(&b""[..]), "GET").is_err());
        assert!(read_response(Cursor::new(&b"HTTP/1.1 200 OK\r\nContent-Type: a"[..]), "GET").is_err());
        assert!(read_response(Cursor::new(&b"HTTP/1.1 200 OK\r\nContent-Type: a\r\n"[..]), "GET").is_err());
    }

    #[test]
    fn writes_request() {
        let mut out = Vec::new();
        let mut req =
            Request::new("PUT", "/admin/modules/echo/secrets").body(Body::json(&serde_json::json!({"A": "1"})));
        req.bearer = Some("K".into());
        write_request(&mut out, &req, "h:8443").unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("PUT /admin/modules/echo/secrets HTTP/1.1\r\nHost: h:8443\r\n"));
        assert!(s.contains("Authorization: Bearer K\r\n"));
        assert!(s.contains("Content-Length: 9\r\n"));
        assert!(s.ends_with("\r\n\r\n{\"A\":\"1\"}"));
    }
}
