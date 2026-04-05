use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::http::build_response;

pub fn run_python(
    interpreter: &str,
    script: &Path,
    request_method: &str,
    path_info: &str,
    query_string: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> io::Result<Vec<u8>> {
    let mut command = Command::new(interpreter);
    command.arg(script);
    if let Some(parent) = script.parent() {
        command.current_dir(parent);
    }
    command.env("REQUEST_METHOD", request_method);
    command.env("SCRIPT_FILENAME", script);
    command.env("SCRIPT_NAME", script.file_name().and_then(|name| name.to_str()).unwrap_or_default());
    command.env("PATH_INFO", path_info);
    command.env("QUERY_STRING", query_string);
    command.env("CONTENT_LENGTH", body.len().to_string());

    if let Some(content_type) = headers.get("content-type") {
        command.env("CONTENT_TYPE", content_type);
    }

    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(body)?;
    }

    let output = child.wait_with_output()?;
    Ok(render_cgi_output(&output.stdout))
}

fn render_cgi_output(output: &[u8]) -> Vec<u8> {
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

    build_response(status, response_headers, body.to_vec())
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