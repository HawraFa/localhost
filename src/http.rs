use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Delete,
    Head,
    Options,
    Other(String),
}

impl HttpMethod {
    pub fn parse(value: &str) -> Self {
        match value {
            "GET" => Self::Get,
            "POST" => Self::Post,
            "DELETE" => Self::Delete,
            "HEAD" => Self::Head,
            "OPTIONS" => Self::Options,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
            Self::Other(value) => value.as_str(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: HttpMethod,
    pub target: String,
    pub version: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    BadRequest,
    PayloadTooLarge,
}

enum ChunkedParse {
    Incomplete,
    Complete(Vec<u8>, usize),
    TooLarge,
    Invalid,
}

pub fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "OK",
    }
}

pub fn build_response(
    status: u16,
    mut headers: Vec<(String, String)>,
    body: Vec<u8>,
    keep_alive: bool,
) -> Vec<u8> {
    headers.push(("Content-Length".to_string(), body.len().to_string()));
    headers.push((
        "Connection".to_string(),
        if keep_alive {
            "keep-alive".to_string()
        } else {
            "close".to_string()
        },
    ));
    headers.push(("Date".to_string(), http_date_now()));
    headers.push(("Server".to_string(), "localhost/1.0".to_string()));

    let mut response = format!("HTTP/1.1 {} {}\r\n", status, status_reason(status)).into_bytes();
    for (name, value) in headers {
        response.extend_from_slice(name.as_bytes());
        response.extend_from_slice(b": ");
        response.extend_from_slice(value.as_bytes());
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(b"\r\n");
    response.extend_from_slice(&body);
    response
}

pub fn http_date_now() -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Days since epoch (Thu Jan 1 1970)
    let days_since_epoch = secs / 86400;
    let dow = DAYS[((days_since_epoch + 4) % 7) as usize];

    let time_of_day = secs % 86400;
    let h = time_of_day / 3600;
    let m = (time_of_day % 3600) / 60;
    let s = time_of_day % 60;

    // Gregorian calendar calculation
    let mut year = 1970u32;
    let mut remaining_days = days_since_epoch as u32;
    loop {
        let days_in_year = if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) { 366 } else { 365 };
        if remaining_days < days_in_year {
            break;
        }
        remaining_days -= days_in_year;
        year += 1;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = [31u32, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 0usize;
    for (i, &dim) in days_in_month.iter().enumerate() {
        if remaining_days < dim {
            month = i;
            break;
        }
        remaining_days -= dim;
    }
    let day = remaining_days + 1;

    format!("{dow}, {day:02} {} {year} {h:02}:{m:02}:{s:02} GMT", MONTHS[month])
}

pub fn build_text_response(status: u16, body: &str) -> Vec<u8> {
    build_response(
        status,
        vec![("Content-Type".to_string(), "text/html; charset=utf-8".to_string())],
        body.as_bytes().to_vec(),
        true,
    )
}

pub fn parse_request(buffer: &[u8], max_body_size: usize) -> Result<Option<(Request, usize)>, ParseError> {
    let header_end = match find_header_end(buffer) {
        Some(index) => index,
        None => return Ok(None),
    };

    let header_text = std::str::from_utf8(&buffer[..header_end]).map_err(|_| ParseError::BadRequest)?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or(ParseError::BadRequest)?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next().ok_or(ParseError::BadRequest)?;
    let target = request_parts.next().ok_or(ParseError::BadRequest)?;
    let version = request_parts.next().ok_or(ParseError::BadRequest)?;
    if request_parts.next().is_some() {
        return Err(ParseError::BadRequest);
    }

    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(ParseError::BadRequest)?;
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
    }

    let mut body_start = header_end + 4;
    let body = if let Some(value) = headers.get("transfer-encoding") {
        if value.to_ascii_lowercase().contains("chunked") {
            match parse_chunked_body(&buffer[body_start..], max_body_size) {
                ChunkedParse::Incomplete => return Ok(None),
                ChunkedParse::Complete(decoded, consumed) => {
                    body_start += consumed;
                    decoded
                }
                ChunkedParse::TooLarge => return Err(ParseError::PayloadTooLarge),
                ChunkedParse::Invalid => return Err(ParseError::BadRequest),
            }
        } else {
            return Err(ParseError::BadRequest);
        }
    } else {
        let content_length = headers
            .get("content-length")
            .map(|value| value.parse::<usize>().map_err(|_| ParseError::BadRequest))
            .transpose()?
            .unwrap_or(0);

        if content_length > max_body_size {
            return Err(ParseError::PayloadTooLarge);
        }

        if buffer.len() < body_start + content_length {
            return Ok(None);
        }
        let body = buffer[body_start..body_start + content_length].to_vec();
        body_start += content_length;
        body
    };

    Ok(Some((
        Request {
            method: HttpMethod::parse(method),
            target: target.to_string(),
            version: version.to_string(),
            headers,
            body,
        },
        body_start,
    )))
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_chunked_body(buffer: &[u8], max_body_size: usize) -> ChunkedParse {
    let mut offset = 0;
    let mut body = Vec::new();

    loop {
        let line_end = match find_crlf(&buffer[offset..]) {
            Some(value) => value,
            None => return ChunkedParse::Incomplete,
        };
        let size_text = match std::str::from_utf8(&buffer[offset..offset + line_end]) {
            Ok(value) => value,
            Err(_) => return ChunkedParse::Invalid,
        };
        let size = match usize::from_str_radix(size_text.split(';').next().unwrap_or(""), 16) {
            Ok(value) => value,
            Err(_) => return ChunkedParse::Invalid,
        };
        offset += line_end + 2;

        if size == 0 {
            if buffer.len() < offset + 2 {
                return ChunkedParse::Incomplete;
            }
            if &buffer[offset..offset + 2] != b"\r\n" {
                return ChunkedParse::Invalid;
            }
            offset += 2;
            break;
        }

        if body.len().saturating_add(size) > max_body_size {
            return ChunkedParse::TooLarge;
        }

        if buffer.len() < offset + size + 2 {
            return ChunkedParse::Incomplete;
        }
        body.extend_from_slice(&buffer[offset..offset + size]);
        offset += size;
        if &buffer[offset..offset + 2] != b"\r\n" {
            return ChunkedParse::Invalid;
        }
        offset += 2;
    }

    ChunkedParse::Complete(body, offset)
}

fn find_crlf(buffer: &[u8]) -> Option<usize> {
    buffer.windows(2).position(|window| window == b"\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_get_request() {
        let request = b"GET /index.html HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let parsed = parse_request(request, 1024).unwrap().unwrap();
        assert_eq!(parsed.0.method, HttpMethod::Get);
        assert_eq!(parsed.0.target, "/index.html");
        assert_eq!(parsed.1, request.len());
    }

    #[test]
    fn parses_chunked_body() {
        let request = b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        let parsed = parse_request(request, 1024).unwrap().unwrap();
        assert_eq!(parsed.0.method, HttpMethod::Post);
        assert_eq!(parsed.0.body, b"Wikipedia");
        assert_eq!(parsed.1, request.len());
    }

    #[test]
    fn rejects_oversized_body() {
        let request = b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 6\r\n\r\nabcdef";
        let error = parse_request(request, 4).unwrap_err();
        assert_eq!(error, ParseError::PayloadTooLarge);
    }

    #[test]
    fn builds_keep_alive_response() {
        let response = build_response(
            200,
            vec![("Content-Type".to_string(), "text/plain".to_string())],
            b"ok".to_vec(),
            true,
        );

        let response_text = String::from_utf8(response).unwrap();
        assert!(response_text.contains("Connection: keep-alive"));
    }

    #[test]
    fn builds_close_response() {
        let response = build_response(
            200,
            vec![("Content-Type".to_string(), "text/plain".to_string())],
            b"ok".to_vec(),
            false,
        );

        let response_text = String::from_utf8(response).unwrap();
        assert!(response_text.contains("Connection: close"));
    }
}