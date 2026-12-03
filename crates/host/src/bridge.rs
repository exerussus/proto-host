//! `protohost api` — мост stdin/stdout ↔ админ-сокет хоста. Так `ph` на ПК ходит в хост через ssh:
//! `ssh root@сервер protohost api`. Доступ к сокету есть только у root.

use crate::paths::HostPaths;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;

pub fn run(paths: &HostPaths) -> i32 {
    let socket = paths.admin_socket();
    let stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("protohost api: {}: {e} (хост не запущен или нет прав root)", socket.display());
            return 1;
        }
    };
    let mut to_host = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("protohost api: {e}");
            return 1;
        }
    };
    let writer = std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to_host.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        // запрос передан — половина соединения закрывается, ответ продолжает идти
        let _ = to_host.shutdown(Shutdown::Write);
    });
    let mut from_host = stream;
    let mut stdout = std::io::stdout().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from_host.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stdout.write_all(&buf[..n]).is_err() {
                    break;
                }
                let _ = stdout.flush();
            }
        }
    }
    drop(writer);
    0
}
