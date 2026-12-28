// Synthetic child compiled by the tests only. No dependencies or model loading.
use std::env;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;

fn main() {
    let args: Vec<_> = env::args().collect();
    let arg = |flag| &args[args.iter().position(|s| s == flag).unwrap() + 1];
    assert_eq!(arg("--host"), "127.0.0.1");
    assert_eq!(arg("--ctx-size"), "4096");
    assert_eq!(arg("--parallel"), "1");
    assert!(args.iter().any(|s| s == "--jinja"));
    if arg("--model") != "foreign" {
        let threads = arg("--threads").parse::<usize>().unwrap();
        assert!(threads > 0);
        let batch = arg("--threads-batch").parse::<usize>().unwrap();
        assert!((threads..=512).contains(&batch));
    }
    #[cfg(windows)]
    assert!(env::var_os("SystemRoot").is_some_and(|root| Path::new(&root).is_absolute()));
    assert!(env::vars_os().all(|(key, _)| cfg!(windows) && key.eq_ignore_ascii_case("SystemRoot")));
    let id = arg("--alias").as_str();
    if id == "exit" {
        return;
    }
    let port: u16 = arg("--port").parse().unwrap();
    let listener = TcpListener::bind((
        "127.0.0.1",
        if id == "wrong-port" && arg("--model") != "foreign" {
            0
        } else {
            port
        },
    ))
    .unwrap();
    let path = Path::new(arg("--model"));
    let path = std::fs::read_link(path).unwrap_or_else(|_| path.to_owned());
    let marker = path.with_extension("pid");
    std::fs::write(marker, std::process::id().to_string()).unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let mut input = BufReader::new(&stream);
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        if id == "hang" {
            std::thread::park();
        }
        if line.starts_with("POST /v1/chat/completions ") {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
            stream
                .write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"synthetic\"}}]}\n\n")
                .unwrap();
            stream.write_all(b"data: [DONE]\n\n").unwrap();
            continue;
        }
        let (status, body) = if line.starts_with("GET /health ") {
            if id == "loading" {
                ("503 Loading", String::new())
            } else {
                ("200 OK", r#"{"status":"ok"}"#.to_owned())
            }
        } else {
            assert!(line.starts_with("GET /v1/models "));
            match id {
                "redirect" => ("302 Found\r\nLocation: /other", String::new()),
                "oversized" => ("200 OK", " ".repeat(70_000)),
                "wrong" => ("200 OK", r#"{"data":[{"id":"prefix-wrong"}]}"#.to_owned()),
                _ => ("200 OK", format!(r#"{{"data":[{{"id":"{id}"}}]}}"#)),
            }
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}
