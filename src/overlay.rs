//! Read-only OBS overlay server. Loopback only, GET only, three fixed paths.
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use crate::hub::HUB;
use crate::util::{root, Es, R};

const FALLBACK_PAGE: &str = include_str!("../plugin/overlay.html");

pub fn start(port: u16) -> R<()> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).es()?;
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let _ = serve(stream, port);
            });
        }
    });
    Ok(())
}

fn respond(stream: &mut TcpStream, status: &str, mime: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

fn serve(mut stream: TcpStream, port: u16) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk)?;
        if n == 0 || request.len() + n > 8192 {
            return respond(&mut stream, "400 Bad Request", "text/plain", b"Bad request");
        }
        request.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&request);
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    if method != "GET" {
        return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"Method not allowed");
    }
    // Reject requests addressed to any other host name, so a web page using
    // DNS rebinding cannot read the now-playing data through a browser.
    let host = lines
        .take_while(|l| !l.is_empty())
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("host")).map(|(_, v)| v.trim().to_ascii_lowercase()));
    let allowed = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !host.is_some_and(|h| allowed.contains(&h)) {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"Forbidden");
    }
    let path = target.split(['?', '#']).next().unwrap_or("");
    match path {
        "/state.json" => {
            let body = HUB.state().to_json().to_string();
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", body.as_bytes())
        }
        "/art.png" => respond(&mut stream, "200 OK", "image/png", &HUB.read().1),
        "/" | "/overlay" => {
            // overlay.html beside the executable can be edited for custom styling.
            let page = std::fs::read(root().join("overlay.html")).unwrap_or_else(|_| FALLBACK_PAGE.as_bytes().to_vec());
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", &page)
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", b"Not found"),
    }
}
