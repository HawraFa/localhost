use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::http::build_response;

/// Maximum time we allow a CGI script to run before killing it.
const CGI_TIMEOUT: Duration = Duration::from_secs(10);

pub fn run_python(
    interpreter: &str,
    script: &Path,
    request_method: &str,
    path_info: &str,
    query_string: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
    keep_alive: bool,
) -> io::Result<Vec<u8>> {
    // Resolve to an absolute path so that current_dir + relative arg
    // don't combine into the wrong location (e.g. public/public/hello.py).
    let abs_script = if script.is_absolute() {
        script.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(script)
    };

    let mut command = Command::new(interpreter);
    command.arg(&abs_script);
    if let Some(parent) = abs_script.parent() {
        command.current_dir(parent);
    }
    command.env("PYTHONUNBUFFERED", "1");
    command.env("REQUEST_METHOD", request_method);
    command.env("SCRIPT_FILENAME", &abs_script);
    command.env("SCRIPT_NAME", abs_script.file_name().and_then(|name| name.to_str()).unwrap_or_default());
    command.env("PATH_INFO", path_info);
    command.env("QUERY_STRING", query_string);
    command.env("CONTENT_LENGTH", body.len().to_string());

    if let Some(content_type) = headers.get("content-type") {
        command.env("CONTENT_TYPE", content_type);
    }

    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;

    // Write stdin, then close it so the script sees EOF.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(body);
        // stdin is dropped / closed here
    }

    // Read stdout with a deadline so a hung script cannot block the server.
    let deadline = Instant::now() + CGI_TIMEOUT;
    let mut stdout_output = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let mut buf = [0u8; 4096];
        loop {
            if Instant::now() >= deadline {
                let _ = child.kill();
                break;
            }
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => stdout_output.extend_from_slice(&buf[..n]),
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    // Reap the child process.
    let _ = child.wait();

    Ok(render_cgi_output(&stdout_output, keep_alive))
}

fn render_cgi_output(output: &[u8], keep_alive: bool) -> Vec<u8> {
    if output.starts_with(b"HTTP/") {
        return output.to_vec();
    }

    let (headers, body) = split_headers_body(output);
    let mut status = 200;
    let mut response_headers = Vec::new();

    for line in headers.lines() {
        if let Some((name, value)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if key == "status" {
                if let Some(code) = value.split_whitespace().next().and_then(|part| part.parse::<u16>().ok()) {
                    status = code;
                }
            } else {
                response_headers.push((name.trim().to_string(), value));
            }
        }
    }

    if !response_headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("Content-Type")) {
        response_headers.push(("Content-Type".to_string(), "text/html; charset=utf-8".to_string()));
    }

    build_response(status, response_headers, body.to_vec(), keep_alive)
}

fn split_headers_body(output: &[u8]) -> (String, &[u8]) {
    if let Some(position) = output.windows(4).position(|window| window == b"\r\n\r\n") {
        let headers = String::from_utf8_lossy(&output[..position]).into_owned();
        return (headers, &output[position + 4..]);
    }

    if let Some(position) = output.windows(2).position(|window| window == b"\n\n") {
        let headers = String::from_utf8_lossy(&output[..position]).into_owned();
        return (headers, &output[position + 2..]);
    }

    (String::new(), output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_plain_cgi_output() {
        let output = b"Content-Type: text/plain\r\nStatus: 201 Created\r\n\r\ncreated";
        let response = render_cgi_output(output, false);
        let response_text = String::from_utf8(response).unwrap();
        assert!(response_text.starts_with("HTTP/1.1 201 Created"));
        assert!(response_text.contains("Connection: close"));
        assert!(response_text.contains("created"));
    }

    #[test]
    fn defaults_cgi_content_type() {
        let output = b"Status: 200 OK\r\n\r\nbody";
        let response = render_cgi_output(output, true);
        let response_text = String::from_utf8(response).unwrap();
        assert!(response_text.contains("Content-Type: text/html; charset=utf-8"));
        assert!(response_text.contains("Connection: keep-alive"));
    }

    #[test]
    fn preserves_body_only_output() {
        let output = b"plain body";
        let response = render_cgi_output(output, true);
        let response_text = String::from_utf8(response).unwrap();
        assert!(response_text.starts_with("HTTP/1.1 200 OK"));
        assert!(response_text.ends_with("plain body"));
    }
}