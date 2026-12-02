//! `moth-logview` — a tiny localhost HTTP viewer for a [`RingLog`].
//!
//! On a jailed iPhone with no computer, this is how you read Moth's output:
//! the loader starts `serve(log, "127.0.0.1:8787")`, you open
//! `http://127.0.0.1:8787` in Safari, and the page auto-refreshes with the
//! captured frames/recon lines. Pure `std::net`; no dependencies; fully
//! host-testable.
//!
//! It is a debug/bring-up tool: localhost only, no auth. Do not bind a
//! non-loopback address.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::thread;

use moth_bridge::RingLog;

/// A running viewer. Dropping this does not stop the server thread (it lives
/// for the process); `addr` is the actually-bound address (useful when binding
/// to port 0 in tests).
pub struct Viewer {
    pub addr: SocketAddr,
}

/// Start the viewer on `addr`. Returns once bound; serving continues on a
/// background thread.
pub fn serve<A: ToSocketAddrs>(log: RingLog, addr: A) -> std::io::Result<Viewer> {
    let listener = TcpListener::bind(addr)?;
    let local = listener.local_addr()?;
    thread::Builder::new()
        .name("moth-logview".into())
        .spawn(move || {
            for mut s in listener.incoming().flatten() {
                let _ = handle(&mut s, &log);
            }
        })?;
    Ok(Viewer { addr: local })
}

fn handle(stream: &mut TcpStream, log: &RingLog) -> std::io::Result<()> {
    // Read and discard the request; we serve the same page for any path.
    let mut buf = [0u8; 1024];
    let _ = stream.read(&mut buf);
    let body = render_html(&log.snapshot());
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(resp.as_bytes())
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_html(lines: &[String]) -> String {
    let mut body = String::new();
    body.push_str(
        "<!doctype html><html><head><meta charset=utf-8>\
         <meta name=viewport content='width=device-width,initial-scale=1'>\
         <meta http-equiv=refresh content=2>\
         <title>Moth log</title>\
         <style>body{background:#111;color:#ddd;font:13px ui-monospace,Menlo,monospace;margin:0;padding:10px}\
         h1{font-size:14px;color:#8ad}pre{white-space:pre-wrap;word-break:break-all;margin:0}</style>\
         </head><body><h1>Moth log</h1><pre>",
    );
    if lines.is_empty() {
        body.push_str("(no entries yet)");
    } else {
        for l in lines {
            body.push_str(&escape(l));
            body.push('\n');
        }
    }
    body.push_str("</pre></body></html>");
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn serves_log_over_http() {
        let log = RingLog::new(16);
        log.push("HostToGuest UiOpBatch len=12 [00 00 00 00]");
        log.push("recon: __TEXT vm=0x100000000");
        let v = serve(log.clone(), "127.0.0.1:0").expect("bind");

        let mut s = TcpStream::connect(v.addr).unwrap();
        s.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();

        assert!(
            resp.starts_with("HTTP/1.1 200 OK"),
            "got: {}",
            &resp[..resp.len().min(40)]
        );
        assert!(resp.contains("UiOpBatch len=12"));
        assert!(resp.contains("recon: __TEXT"));
    }

    #[test]
    fn escapes_html() {
        assert_eq!(escape("<a> & <b>"), "&lt;a&gt; &amp; &lt;b&gt;");
    }
}
