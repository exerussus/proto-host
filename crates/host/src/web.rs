//! HTTP-основа: тип тела, ответы, файл как тело, приём тела в файл, сервер на TCP и unix-сокете.

use crate::error::{HostError, HostResult};
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};

pub type HostBody = BoxBody<Bytes, io::Error>;
pub type Resp = Response<HostBody>;

pub fn full(bytes: impl Into<Bytes>) -> HostBody {
    Full::new(bytes.into()).map_err(|never| match never {}).boxed()
}

pub fn json<T: Serialize + ?Sized>(status: u16, value: &T) -> Resp {
    let body = serde_json::to_vec_pretty(value).unwrap_or_default();
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json; charset=utf-8")
        .body(full(body))
        .expect("ответ")
}

pub fn text(status: u16, value: impl Into<String>) -> Resp {
    Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(full(value.into()))
        .expect("ответ")
}

pub fn error(e: &HostError) -> Resp {
    json(e.status, &serde_json::json!({ "error": e.message }))
}

/// Файл как тело ответа; `remove_after` — удалить файл, когда ответ отдан или брошен.
pub async fn file(path: PathBuf, content_type: &str, remove_after: bool) -> HostResult<Resp> {
    let f = tokio::fs::File::open(&path).await?;
    let len = f.metadata().await?.len();
    let body = FileBody {
        file: f,
        buf: vec![0u8; 64 * 1024].into_boxed_slice(),
        left: len,
        cleanup: remove_after.then_some(path),
    };
    Ok(Response::builder().status(200).header("Content-Type", content_type).body(body.boxed()).expect("ответ"))
}

struct FileBody {
    file: tokio::fs::File,
    buf: Box<[u8]>,
    left: u64,
    cleanup: Option<PathBuf>,
}

impl Body for FileBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.left == 0 {
            return Poll::Ready(None);
        }
        let want = this.buf.len().min(this.left.min(usize::MAX as u64) as usize);
        let mut rb = ReadBuf::new(&mut this.buf[..want]);
        match Pin::new(&mut this.file).poll_read(cx, &mut rb) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
            Poll::Ready(Ok(())) => {
                let n = rb.filled().len();
                if n == 0 {
                    return Poll::Ready(Some(Err(io::Error::new(io::ErrorKind::UnexpectedEof, "файл укоротился"))));
                }
                this.left -= n as u64;
                Poll::Ready(Some(Ok(Frame::data(Bytes::copy_from_slice(rb.filled())))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

impl Drop for FileBody {
    fn drop(&mut self) {
        if let Some(p) = self.cleanup.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Тело запроса в файл, не больше `limit` байт. Не вышло — файла не остаётся.
pub async fn save_body(body: Incoming, path: &std::path::Path, limit: u64) -> HostResult<u64> {
    let r = write_body(body, path, limit).await;
    if r.is_err() {
        let _ = tokio::fs::remove_file(path).await;
    }
    r
}

async fn write_body(mut body: Incoming, path: &std::path::Path, limit: u64) -> HostResult<u64> {
    let mut f = tokio::fs::File::create(path).await?;
    let mut total = 0u64;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| HostError::bad(format!("обрыв загрузки: {e}")))?;
        if let Ok(data) = frame.into_data() {
            total += data.len() as u64;
            if total > limit {
                return Err(HostError { status: 413, message: format!("больше {} МБ", limit / 1024 / 1024) });
            }
            f.write_all(&data).await?;
        }
    }
    f.flush().await?;
    Ok(total)
}

/// Тело запроса целиком в память (JSON), не больше `limit`.
pub async fn read_body(mut body: Incoming, limit: usize) -> HostResult<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| HostError::bad(format!("обрыв запроса: {e}")))?;
        if let Ok(data) = frame.into_data() {
            if out.len() + data.len() > limit {
                return Err(HostError { status: 413, message: "слишком большой запрос".into() });
            }
            out.extend_from_slice(&data);
        }
    }
    Ok(out)
}

pub fn query(req: &Request<Incoming>, name: &str) -> Option<String> {
    let q = req.uri().query()?;
    for pair in q.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == name {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub type Handler = Arc<dyn Fn(Request<Incoming>) -> Pin<Box<dyn Future<Output = Resp> + Send>> + Send + Sync>;

/// Обслуживать соединения из `listener`, пока жив процесс.
pub async fn serve_tcp(listener: tokio::net::TcpListener, handler: Handler) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let _ = stream.set_nodelay(true);
        spawn_conn(TokioIo::new(stream), handler.clone());
    }
}

pub async fn serve_unix(listener: tokio::net::UnixListener, handler: Handler) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        spawn_conn(TokioIo::new(stream), handler.clone());
    }
}

fn spawn_conn<S>(io: TokioIo<S>, handler: Handler)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let svc = hyper::service::service_fn(move |req| {
            let h = handler.clone();
            // отдельной задачей: клиент оборвал связь — начатая выкатка, бэкап или восстановление доходят до конца
            async move {
                let resp = tokio::spawn(h(req)).await;
                Ok::<_, std::convert::Infallible>(
                    resp.unwrap_or_else(|_| error(&HostError::internal("внутренняя ошибка хоста"))),
                )
            }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .keep_alive(true)
            .half_close(true)
            .serve_connection(io, svc)
            .await;
    });
}

#[cfg(test)]
mod tests {
    use super::percent_decode;

    #[test]
    fn decode() {
        assert_eq!(percent_decode("a%20b+c"), "a b c");
        assert_eq!(percent_decode("x%2"), "x%2");
        assert_eq!(percent_decode("%D0%BF"), "п");
    }
}
