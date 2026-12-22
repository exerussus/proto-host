//! Как достучаться до админ-API хоста: напрямую по HTTP(S) с админ-ключом или через ssh
//! (`ssh <цель> protohost api` — на сервере это мост к админ-сокету хоста, доступный только root).

use crate::error::{PhError, Result};
use crate::http::{read_response, write_request, Request, Response, SendError};
use crate::target::HttpTarget;
use std::io::{self, BufReader, Read};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IO_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Отправка сорвалась: ответ, если он есть, уже в пути.
const LATE_ANSWER: Duration = Duration::from_secs(10);

pub enum Transport {
    Http(HttpTarget),
    Ssh(String),
    /// На самом сервере: прямо в админ-сокет хоста.
    #[cfg(unix)]
    Local(std::path::PathBuf),
}

impl Transport {
    pub fn send(&self, req: Request) -> Result<Response> {
        match self {
            Transport::Http(t) => send_http(t, req),
            Transport::Ssh(target) => send_ssh(target, req),
            #[cfg(unix)]
            Transport::Local(socket) => send_local(socket, req),
        }
    }
}

/// Админ-сокет хоста на этой машине, если он есть (ph запущен на сервере).
#[cfg(unix)]
pub fn local_socket() -> Option<std::path::PathBuf> {
    let root =
        std::env::var("PROTOHOST_ROOT").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/var/lib/proto-host".into());
    let p = std::path::Path::new(&root).join("admin.sock");
    p.exists().then_some(p)
}

#[cfg(unix)]
fn send_local(socket: &std::path::Path, req: Request) -> Result<Response> {
    use std::os::unix::net::UnixStream;
    let fail = |e: &dyn std::fmt::Display| PhError::new(format!("хост на этой машине ({}): {e}", socket.display()));
    let mut stream = UnixStream::connect(socket).map_err(|e| fail(&e))?;
    let sent = write_request(&mut stream, &req, "protohost");
    let _ = stream.shutdown(std::net::Shutdown::Write);
    if sent.is_err() {
        let _ = stream.set_read_timeout(Some(LATE_ANSWER));
    }
    answer(sent, || read_response(BufReader::new(stream), req.method), &|e| fail(e))
}

/// Сервер может отказать, не дочитав тело (неверный ключ, слишком большой файл), — тогда важен его ответ, а не
/// ошибка отправки.
fn answer(
    sent: std::result::Result<(), SendError>,
    read: impl FnOnce() -> io::Result<Response>,
    fail: &dyn Fn(&io::Error) -> PhError,
) -> Result<Response> {
    match sent {
        Ok(()) => read().map_err(|e| fail(&e)),
        Err(SendError::File(e)) => Err(e.into()),
        Err(SendError::Net(e)) => match read() {
            Ok(resp) if !resp.ok() => Ok(resp),
            _ => Err(fail(&e)),
        },
    }
}

/// Только чтение из TLS: обычный поток rustls перед чтением дописывает неотправленное и на закрытом сервером
/// соединении падает, не дойдя до ответа.
struct TlsRead(rustls::StreamOwned<rustls::ClientConnection, TcpStream>);

impl Read for TlsRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.0.conn.reader().read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                other => return other,
            }
            if self.0.conn.read_tls(&mut self.0.sock)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.0.conn.process_new_packets().map_err(io::Error::other)?;
        }
    }
}

// -- HTTP(S) ---------------------------------------------------------------

fn send_http(t: &HttpTarget, req: Request) -> Result<Response> {
    let unreachable = |e: &dyn std::fmt::Display| PhError::new(format!("сервер недоступен ({}): {e}", t.url()));
    let addrs = (t.host.as_str(), t.port).to_socket_addrs().map_err(|e| unreachable(&e))?;
    let mut last: Option<io::Error> = None;
    let mut sock = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(s) => {
                sock = Some(s);
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    let sock = match sock {
        Some(s) => s,
        None => return Err(unreachable(&last.map(|e| e.to_string()).unwrap_or_else(|| "адрес не найден".into()))),
    };
    sock.set_read_timeout(Some(IO_TIMEOUT))?;
    sock.set_write_timeout(Some(IO_TIMEOUT))?;
    let _ = sock.set_nodelay(true);
    let host = t.host_header();
    let method = req.method;

    if !t.tls {
        let mut sock = sock;
        let sent = write_request(&mut sock, &req, &host);
        if sent.is_err() {
            sock.set_read_timeout(Some(LATE_ANSWER))?;
        }
        return answer(sent, || read_response(BufReader::new(sock), method), &|e| unreachable(e));
    }

    let name = rustls::pki_types::ServerName::try_from(t.host.clone())
        .map_err(|_| PhError::new(format!("«{}»: неверное имя сервера", t.host)))?;
    let conn = rustls::ClientConnection::new(tls_config()?, name).map_err(|e| unreachable(&e))?;
    let mut tls = rustls::StreamOwned::new(conn, sock);
    let sent = write_request(&mut tls, &req, &host);
    if sent.is_err() {
        tls.sock.set_read_timeout(Some(LATE_ANSWER))?;
        return answer(sent, || read_response(BufReader::new(TlsRead(tls)), method), &|e| unreachable(e));
    }
    read_response(BufReader::new(tls), method).map_err(|e| unreachable(&e))
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    if let Some(c) = CONFIG.get() {
        return Ok(c.clone());
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| PhError::new(format!("TLS: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(CONFIG.get_or_init(|| Arc::new(config)).clone())
}

// -- ssh -------------------------------------------------------------------

/// Программа ssh; PH_SSH — другая (для проверок).
fn ssh_program() -> String {
    std::env::var("PH_SSH").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh".into())
}

/// Аргументы ssh без интерактивных вопросов: ключ не подошёл — ошибка, а не запрос пароля.
pub fn ssh_args(target: &str) -> Vec<String> {
    ["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=30", target, "protohost", "api"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn send_ssh(target: &str, req: Request) -> Result<Response> {
    let program = ssh_program();
    let mut cmd = Command::new(&program);
    // без окна консоли: ph могут вызывать окна без консоли (Deck), тогда ssh открыл бы своё
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .args(ssh_args(target))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| PhError::new(format!("не запустить {program}: {e} (нужен OpenSSH-клиент)")))?;

    let stderr = Arc::new(Mutex::new(Vec::new()));
    let err_thread = {
        let mut pipe = child.stderr.take().expect("stderr");
        let sink = stderr.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            sink.lock().map(|mut s| s.extend_from_slice(&buf)).ok();
        })
    };

    // тело пишет отдельный поток: сервер может ответить, не дочитав (например, отказ), — без взаимной блокировки
    let method = req.method;
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || write_request(&mut stdin, &req, "protohost"));

    let stdout = child.stdout.take().expect("stdout");
    match read_response(BufReader::new(stdout), method) {
        Ok(mut resp) => {
            if let Ok(Err(SendError::File(e))) = writer.join() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
            let body = std::mem::replace(&mut resp.body, Box::new(io::empty()));
            resp.body = Box::new(SshBody { body, child: Some(child), err_thread: Some(err_thread) });
            Ok(resp)
        }
        Err(e) => {
            let sent = writer.join();
            let status = child.wait().ok();
            if let Ok(Err(SendError::File(e))) = sent {
                return Err(e.into());
            }
            let _ = err_thread.join();
            let text = stderr.lock().map(|s| String::from_utf8_lossy(&s).trim().to_string()).unwrap_or_default();
            Err(ssh_error(target, status.and_then(|s| s.code()), &text, &e))
        }
    }
}

fn ssh_error(target: &str, code: Option<i32>, stderr: &str, e: &io::Error) -> PhError {
    let mut msg = format!("ssh {target}: ");
    if stderr.contains("protohost: command not found") || stderr.contains("protohost: not found") {
        msg.push_str("на сервере нет proto-host 1.0 (команды protohost); обновите хост установщиком");
    } else if !stderr.is_empty() {
        msg.push_str(stderr.lines().last().unwrap_or(stderr));
        if code == Some(255) && stderr.contains("Permission denied") {
            msg.push_str(" — ssh-ключ этого ПК не добавлен на сервер");
        }
    } else {
        msg.push_str(&e.to_string());
    }
    PhError::new(msg)
}

/// Тело ответа через ssh: когда дочитано или брошено — процесс ssh завершается.
struct SshBody {
    body: Box<dyn Read + Send>,
    child: Option<Child>,
    err_thread: Option<std::thread::JoinHandle<()>>,
}

impl Read for SshBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.body.read(buf)
    }
}

impl Drop for SshBody {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        if let Some(t) = self.err_thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::http::Request;
    use std::os::unix::fs::PermissionsExt;

    /// Подставной ssh: читает запрос со stdin и отвечает как хост.
    fn fake_ssh(dir: &std::path::Path, script: &str) -> std::path::PathBuf {
        let path = dir.join("fake-ssh.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn ssh_roundtrip_and_errors() {
        let dir = std::env::temp_dir().join(format!("ph-ssh-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // ответ после того, как запрос прочитан (как у настоящего моста)
        let ok = fake_ssh(
            &dir,
            r#"head -n 1 > /dev/null; printf 'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{"ok":true}'"#,
        );
        std::env::set_var("PH_SSH", &ok);
        let resp = send_ssh("root@x", Request::new("GET", "/admin/status")).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.bytes().unwrap(), br#"{"ok":true}"#);

        let missing = fake_ssh(&dir, "echo 'bash: line 1: protohost: command not found' >&2; exit 127");
        std::env::set_var("PH_SSH", &missing);
        let err = send_ssh("root@x", Request::new("GET", "/admin/status")).err().unwrap();
        assert!(err.message.contains("нет proto-host 1.0"), "{}", err.message);

        let denied = fake_ssh(&dir, "echo 'root@x: Permission denied (publickey).' >&2; exit 255");
        std::env::set_var("PH_SSH", &denied);
        let err = send_ssh("root@x", Request::new("GET", "/admin/status")).err().unwrap();
        assert!(err.message.contains("ssh-ключ"), "{}", err.message);

        // сервер отказал, не дочитав тело: виден его ответ, а не обрыв отправки
        let big = dir.join("big.zip");
        std::fs::write(&big, vec![0u8; 8 << 20]).unwrap();
        let send = |path: std::path::PathBuf| {
            Request::new("POST", "/x").body(crate::http::Body::File { path, content_type: "application/zip" })
        };
        let refuse = fake_ssh(&dir, r"head -n 1 > /dev/null; printf 'HTTP/1.1 401 No\r\nContent-Length: 2\r\n\r\nno'");
        std::env::set_var("PH_SSH", &refuse);
        assert_eq!(send_ssh("root@x", send(big)).unwrap().status, 401);
        // свой файл не открылся: ответа сервера не ждать
        let started = std::time::Instant::now();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let t = HttpTarget::parse(&format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port())).unwrap();
        let err = send_http(&t, send(dir.join("нет.zip"))).err().unwrap();
        assert!(err.message.contains("нет.zip"), "{}", err.message);
        assert!(started.elapsed() < Duration::from_secs(5));

        std::env::remove_var("PH_SSH");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
