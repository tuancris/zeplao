use super::DocumentPreview;
use base64::Engine;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::Arc,
    time::{Duration, Instant},
};

fn page(doc: &DocumentPreview, name: &str) -> String {
    let (bytes, ext) = &doc.source;
    let text = if ext == "docx" {
        crate::doc_preview::extract_docx(bytes).ok()
    } else {
        None
    };
    let sheets = doc.sheets.get().and_then(|s| s.as_ref().ok());
    let data = serde_json::to_string(&(
        name,
        ext,
        text.as_ref().unwrap_or(&doc.text),
        sheets,
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
    .unwrap();
    include_str!("browser_doc.html").replacen("__DATA__", &data.replace('<', "\\u003c"), 1)
}

// Serve one self-contained page. No document files on disk or public viewer URLs.
pub(super) fn open(doc: Arc<DocumentPreview>, name: String) -> Result<(), String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let mut key = [0; 16];
    getrandom::fill(&mut key).map_err(|e| e.to_string())?;
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key);
    super::messages::open_external_url(&format!("http://{addr}/{token}"))?;
    std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
            let mut reader = BufReader::new((&stream).take(16384));
            let mut line = String::new();
            if reader.read_line(&mut line).is_err()
                || line.trim() != format!("GET /{token} HTTP/1.1")
            {
                continue;
            }
            let mut host = false;
            loop {
                line.clear();
                if reader.read_line(&mut line).is_err() || line.is_empty() {
                    host = false;
                    break;
                }
                if line == "\r\n" {
                    break;
                }
                host |= line.trim().eq_ignore_ascii_case(&format!("Host: {addr}"));
            }
            if !host {
                continue;
            }
            let html = page(&doc, &name);
            let _=write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; frame-src blob:; base-uri 'none'\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",html.len(),html);
            break;
        }
    });
    Ok(())
}

#[test]
fn browser_page_escapes_untrusted_document() {
    let doc = DocumentPreview {
        text: "</script><img>".into(),
        source: (b"abc".to_vec(), "txt".into()),
        started: Default::default(),
        sheets: Default::default(),
    };
    let html = page(&doc, "</script>.txt");
    assert_eq!(html.matches("</script>").count(), 1);
    assert!(html.contains("YWJj"));
    assert!(!html.contains("<img>"));
}
