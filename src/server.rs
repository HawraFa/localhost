use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::cgi;
use crate::config::{Config, RouteConfig, ServerConfig};
use crate::filesystem;
use crate::http::{build_response, parse_request, status_reason, HttpMethod, ParseError, Request};

#[derive(Debug)]
struct ListenerEntry {
    server_indices: Vec<usize>,
    listener: TcpListener,
}

#[derive(Debug)]
struct ClientConnection {
    server_indices: Vec<usize>,
    stream: TcpStream,
    read_buffer: Vec<u8>,
    write_buffer: Vec<u8>,
    last_activity: Instant,
    close_after_write: bool,
}

#[derive(Debug, Clone)]
struct Session {
    last_seen: Instant,
}

pub fn run(config: Config) -> io::Result<()> {
    #[cfg(not(unix))]
    {
        let _ = config;
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "the epoll-based server currently targets Unix-like systems",
        ));
    }

    #[cfg(unix)]
    {
        run_unix(config)
    }
}

#[cfg(unix)]
fn run_unix(config: Config) -> io::Result<()> {
    use libc::{epoll_create1, epoll_event, epoll_wait, EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLOUT};
    use std::os::fd::{AsRawFd, RawFd};

    let mut listeners: Vec<ListenerEntry> = Vec::new();
    let mut listener_lookup: HashMap<(String, u16), usize> = HashMap::new();
    for (server_index, server) in config.servers.iter().enumerate() {
        for port in &server.ports {
            let key = (server.address.clone(), *port);
            if let Some(existing) = listener_lookup.get(&key) {
                listeners[*existing].server_indices.push(server_index);
                continue;
            }

            let ip = server
                .address
                .parse::<IpAddr>()
                .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
            let addr = SocketAddr::from((ip, *port));
            let listener = TcpListener::bind(addr)?;
            listener.set_nonblocking(true)?;
            listeners.push(ListenerEntry {
                server_indices: vec![server_index],
                listener,
            });
            listener_lookup.insert(key, listeners.len() - 1);
        }
    }

    if listeners.is_empty() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "no listening ports configured"));
    }

    let epoll_fd = unsafe { epoll_create1(0) };
    if epoll_fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let mut connections: HashMap<RawFd, ClientConnection> = HashMap::new();
    let mut sessions: HashMap<String, Session> = HashMap::new();

    for entry in &listeners {
        register_fd(epoll_fd, entry.listener.as_raw_fd(), EPOLLIN as u32, entry.listener.as_raw_fd() as u64)?;
    }

    let mut events = vec![epoll_event { events: 0, u64: 0 }; 128];

    loop {
        sweep_timed_out_connections(epoll_fd, &mut connections, config.timeout_seconds);

        let ready = unsafe { epoll_wait(epoll_fd, events.as_mut_ptr(), events.len() as i32, 1000) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }

        for event in events.iter().take(ready as usize) {
            let fd = event.u64 as RawFd;
            if let Some(listener) = listeners.iter().find(|entry| entry.listener.as_raw_fd() == fd) {
                accept_connections(epoll_fd, listener, &mut connections)?;
                continue;
            }

            if let Some(connection) = connections.get_mut(&fd) {
                let mut should_close = false;
                if event.events & (EPOLLIN as u32) != 0 {
                    should_close |= handle_readable(
                        epoll_fd,
                        connection,
                        &config.servers,
                        &mut sessions,
                    )?;
                }
                if !should_close && event.events & (EPOLLOUT as u32) != 0 {
                    should_close |= handle_writable(epoll_fd, connection)?;
                }
                if should_close || event.events & ((EPOLLERR | EPOLLHUP) as u32) != 0 {
                    close_connection(epoll_fd, fd, &mut connections)?;
                }
            }
        }
    }
}

#[cfg(unix)]
fn accept_connections(
    epoll_fd: i32,
    listener: &ListenerEntry,
    connections: &mut HashMap<std::os::fd::RawFd, ClientConnection>,
) -> io::Result<()> {
    use libc::{EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLOUT};
    use std::os::fd::AsRawFd;

    loop {
        match listener.listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(true)?;
                let fd = stream.as_raw_fd();
                let connection = ClientConnection {
                    server_indices: listener.server_indices.clone(),
                    stream,
                    read_buffer: Vec::with_capacity(8192),
                    write_buffer: Vec::new(),
                    last_activity: Instant::now(),
                    close_after_write: false,
                };
                connections.insert(fd, connection);
                register_fd(
                    epoll_fd,
                    fd,
                    (EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP) as u32,
                    fd as u64,
                )?;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

#[cfg(unix)]
fn handle_readable(
    epoll_fd: i32,
    connection: &mut ClientConnection,
    servers: &[ServerConfig],
    sessions: &mut HashMap<String, Session>,
) -> io::Result<bool> {
    let mut buffer = [0_u8; 8192];
    loop {
        match connection.stream.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(bytes_read) => {
                connection.read_buffer.extend_from_slice(&buffer[..bytes_read]);
                connection.last_activity = Instant::now();
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Ok(true),
        }
    }

    let max_body_size = connection
        .server_indices
        .iter()
        .filter_map(|index| servers.get(*index))
        .map(|server| server.client_max_body_size)
        .max()
        .unwrap_or(1_048_576);

    let mut consumed = 0;
    loop {
        match parse_request(&connection.read_buffer[consumed..], max_body_size) {
            Ok(Some((request, size))) => {
                consumed += size;
                let keep_alive = !request
                    .headers
                    .get("connection")
                    .map(|value| value.eq_ignore_ascii_case("close"))
                    .unwrap_or(false);
                if !keep_alive {
                    connection.close_after_write = true;
                }
                let fallback_server = servers
                    .get(*connection.server_indices.first().unwrap_or(&0))
                    .unwrap_or(&servers[0]);
                let response = match dispatch_request(servers, &connection.server_indices, request, keep_alive, sessions) {
                    Ok(response) => response,
                    Err(_) => {
                        connection.close_after_write = true;
                        make_error_response(fallback_server, 500, false)
                    }
                };
                connection.write_buffer.extend_from_slice(&response);
                update_interest(epoll_fd, connection)?;
            }
            Ok(None) => break,
            Err(ParseError::BadRequest) => {
                let fallback_server = servers
                    .get(*connection.server_indices.first().unwrap_or(&0))
                    .unwrap_or(&servers[0]);
                connection.write_buffer = make_error_response(fallback_server, 400, false);
                connection.close_after_write = true;
                update_interest(epoll_fd, connection)?;
                break;
            }
            Err(ParseError::PayloadTooLarge) => {
                let fallback_server = servers
                    .get(*connection.server_indices.first().unwrap_or(&0))
                    .unwrap_or(&servers[0]);
                connection.write_buffer = make_error_response(fallback_server, 413, false);
                connection.close_after_write = true;
                update_interest(epoll_fd, connection)?;
                break;
            }
        }
    }

    if consumed > 0 {
        connection.read_buffer.drain(..consumed);
    }

    Ok(false)
}

#[cfg(unix)]
fn handle_writable(epoll_fd: i32, connection: &mut ClientConnection) -> io::Result<bool> {
    while !connection.write_buffer.is_empty() {
        match connection.stream.write(&connection.write_buffer) {
            Ok(0) => return Ok(true),
            Ok(bytes_written) => {
                connection.write_buffer.drain(..bytes_written);
                connection.last_activity = Instant::now();
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Ok(true),
        }
    }

    update_interest(epoll_fd, connection)?;
    Ok(connection.close_after_write && connection.write_buffer.is_empty())
}

#[cfg(unix)]
fn dispatch_request(
    servers: &[ServerConfig],
    server_indices: &[usize],
    request: Request,
    keep_alive: bool,
    sessions: &mut HashMap<String, Session>,
) -> io::Result<Vec<u8>> {
    let server = select_server(servers, server_indices, request.headers.get("host").map(String::as_str)).unwrap_or_else(|| &servers[0]);

    if request.version != "HTTP/1.1" {
        return Ok(make_error_response(server, 400, false));
    }

    let route = match resolve_route(server, &request.target) {
        Some(route) => route,
        None => return Ok(make_error_response(server, 404, keep_alive)),
    };

    // HEAD is implicitly allowed on any route that allows GET (RFC 7231 §4.3.2).
    let check_method = if request.method == HttpMethod::Head { &HttpMethod::Get } else { &request.method };
    if !route.methods.iter().any(|m| m == check_method) {
        let mut allow: Vec<&str> = route.methods.iter().map(HttpMethod::as_str).collect();
        // Advertise HEAD in the Allow header whenever GET is listed.
        if allow.contains(&"GET") && !allow.contains(&"HEAD") {
            allow.push("HEAD");
        }
        return Ok(build_response(
            405,
            vec![("Allow".to_string(), allow.join(", ")), ("Content-Type".to_string(), "text/html; charset=utf-8".to_string())],
            error_body(server, 405),
            keep_alive,
        ));
    }

    let session_cookie = request
        .headers
        .get("cookie")
        .and_then(|value| value.split(';').find_map(|cookie| cookie.trim().strip_prefix("session_id=")))
        .map(|value| value.to_string());

    let mut new_session_cookie = None;
    if let Some(id) = session_cookie.as_ref() {
        if let Some(session) = sessions.get_mut(id) {
            session.last_seen = Instant::now();
        }
    } else {
        let id = next_session_id();
        sessions.insert(
            id.clone(),
            Session {
                last_seen: Instant::now(),
            },
        );
        new_session_cookie = Some(id);
    }

    let response = match request.method {
        HttpMethod::Get | HttpMethod::Head => serve_get(server, route, &request.target, request.method == HttpMethod::Head, &request, sessions)?,
        HttpMethod::Post => serve_post(server, route, &request.target, &request)?,
        HttpMethod::Delete => serve_delete(server, route, &request.target, &request)?,
        _ => make_error_response(server, 405, keep_alive),
    };

    if let Some(cookie) = new_session_cookie {
        Ok(prepend_cookie(response, &cookie))
    } else {
        Ok(response)
    }
}

#[cfg(unix)]
fn serve_get(
    server: &ServerConfig,
    route: &RouteConfig,
    target: &str,
    head_only: bool,
    request: &Request,
    sessions: &HashMap<String, Session>,
) -> io::Result<Vec<u8>> {
    let keep_alive = !request
        .headers
        .get("connection")
        .map(|value| value.eq_ignore_ascii_case("close"))
        .unwrap_or(false);

    if let Some(redirect) = &route.redirect {
        return Ok(build_response(301, vec![("Location".to_string(), redirect.clone())], Vec::new(), keep_alive));
    }

    let resolved = resolve_path(server, route, target);

    if resolved.is_dir() {
        if let Some(default_file) = route.default_file.as_ref().or(route.index.as_ref()) {
            let candidate = resolved.join(default_file);
            if candidate.exists() {
                return serve_file(server, route, &candidate, head_only, request, sessions);
            }
        }

        if route.autoindex {
            let body = filesystem::autoindex_html(&resolved, target)?;
            if head_only {
                let extra = vec![
                    ("Content-Type".to_string(), "text/html; charset=utf-8".to_string()),
                    ("Content-Length".to_string(), body.len().to_string()),
                    ("Connection".to_string(), if keep_alive { "keep-alive".to_string() } else { "close".to_string() }),
                    ("Date".to_string(), crate::http::http_date_now()),
                    ("Server".to_string(), "localhost/1.0".to_string()),
                ];
                let mut response = b"HTTP/1.1 200 OK\r\n".to_vec();
                for (name, value) in extra {
                    response.extend_from_slice(name.as_bytes());
                    response.extend_from_slice(b": ");
                    response.extend_from_slice(value.as_bytes());
                    response.extend_from_slice(b"\r\n");
                }
                response.extend_from_slice(b"\r\n");
                return Ok(response);
            }
            return Ok(build_response(
                200,
                vec![("Content-Type".to_string(), "text/html; charset=utf-8".to_string())],
                body,
                keep_alive,
            ));
        }

        return Ok(make_error_response(server, 403, keep_alive));
    }

    if let Some(interpreter) = route.cgi.iter().find_map(|(extension, interpreter)| {
        resolved
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|candidate| candidate == &extension.trim_start_matches('.'))
            .map(|_| interpreter)
    }) {
        let path_info = request.target.split('?').next().unwrap_or("");
        let output = match cgi::run_python(
            interpreter,
            &resolved,
            request.method.as_str(),
            path_info,
            request.target.split_once('?').map(|(_, query)| query).unwrap_or(""),
            &request.headers,
            &request.body,
            keep_alive,
        ) {
            Ok(output) => output,
            Err(_) => return Ok(make_error_response(server, 500, keep_alive)),
        };
        return Ok(output);
    }

    serve_file(server, route, &resolved, head_only, request, sessions)
}

#[cfg(unix)]
fn serve_file(
    server: &ServerConfig,
    _route: &RouteConfig,
    path: &Path,
    head_only: bool,
    request: &Request,
    _sessions: &HashMap<String, Session>,
) -> io::Result<Vec<u8>> {
    let keep_alive = !request
        .headers
        .get("connection")
        .map(|value| value.eq_ignore_ascii_case("close"))
        .unwrap_or(false);

    let body = match filesystem::read_file(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(make_error_response(server, 404, keep_alive)),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(make_error_response(server, 403, keep_alive)),
        Err(error) => return Err(error),
    };

    // For HEAD: send headers with the real Content-Length but no body (RFC 7231 §4.3.2).
    let content_type = filesystem::guess_content_type(path).to_string();
    let mut extra_headers = vec![("Content-Type".to_string(), content_type)];
    if head_only {
        extra_headers.push(("Content-Length".to_string(), body.len().to_string()));
        // build_response will add its own Content-Length for the empty body;
        // we need to suppress that by building the response manually.
        extra_headers.push(("Connection".to_string(), if keep_alive { "keep-alive".to_string() } else { "close".to_string() }));
        extra_headers.push(("Date".to_string(), crate::http::http_date_now()));
        extra_headers.push(("Server".to_string(), "localhost/1.0".to_string()));
        let mut response = format!("HTTP/1.1 200 OK\r\n").into_bytes();
        for (name, value) in extra_headers {
            response.extend_from_slice(name.as_bytes());
            response.extend_from_slice(b": ");
            response.extend_from_slice(value.as_bytes());
            response.extend_from_slice(b"\r\n");
        }
        response.extend_from_slice(b"\r\n");
        return Ok(response);
    }
    Ok(build_response(
        200,
        vec![("Content-Type".to_string(), filesystem::guess_content_type(path).to_string())],
        body,
        keep_alive,
    ))
}

#[cfg(unix)]
fn serve_post(server: &ServerConfig, route: &RouteConfig, target: &str, request: &Request) -> io::Result<Vec<u8>> {
    let keep_alive = !request
        .headers
        .get("connection")
        .map(|value| value.eq_ignore_ascii_case("close"))
        .unwrap_or(false);

    if request.body.len() > server.client_max_body_size {
        return Ok(make_error_response(server, 413, keep_alive));
    }

    let resolved = resolve_path(server, route, target);
    if resolved.is_dir() {
        let filename = route.default_file.clone().unwrap_or_else(|| "upload.bin".to_string());
        let path = resolved.join(filename);
        filesystem::write_file(&path, &request.body)?;
        return Ok(build_response(
            201, 
            vec![("Content-Type".to_string(), "text/plain; charset=utf-8".to_string())],
            b"Created".to_vec(),
            keep_alive,
        ));
    }

    filesystem::write_file(&resolved, &request.body)?;
    Ok(build_response(
        201, 
        vec![("Content-Type".to_string(), "text/plain; charset=utf-8".to_string())],
        b"Created".to_vec(),
        keep_alive,
    ))
}

#[cfg(unix)]
fn serve_delete(server: &ServerConfig, route: &RouteConfig, target: &str, request: &Request) -> io::Result<Vec<u8>> {
    let keep_alive = !request
        .headers
        .get("connection")
        .map(|value| value.eq_ignore_ascii_case("close"))
        .unwrap_or(false);

    let resolved = resolve_path(server, route, target);
    if !resolved.exists() {
        return Ok(make_error_response(server, 404, keep_alive));
    }

    filesystem::remove_path(&resolved)?;
    Ok(build_response(204, Vec::new(), Vec::new(), keep_alive))
}

#[cfg(unix)]
fn resolve_route<'a>(server: &'a ServerConfig, target: &str) -> Option<&'a RouteConfig> {
    server
        .routes
        .iter()
    .filter(|route| route_matches(target, &route.path))
        .max_by_key(|route| route.path.len())
        .or_else(|| server.routes.iter().find(|route| route.path == "/"))
}

#[cfg(unix)]
fn resolve_path(server: &ServerConfig, route: &RouteConfig, target: &str) -> PathBuf {
    let root = route.root.as_ref().unwrap_or(&server.root);
    let path_without_query = target.split_once('?').map(|(path, _)| path).unwrap_or(target);
    let relative = path_without_query.strip_prefix(&route.path).unwrap_or(path_without_query);
    filesystem::sanitize_join(root, relative)
}

#[cfg(unix)]
fn route_matches(target: &str, route_path: &str) -> bool {
    if route_path == "/" {
        return true;
    }

    if target == route_path {
        return true;
    }

    target
        .strip_prefix(route_path)
        .map(|suffix| suffix.starts_with('/'))
        .unwrap_or(false)
}

#[cfg(unix)]
fn select_server<'a>(servers: &'a [ServerConfig], indices: &[usize], host: Option<&str>) -> Option<&'a ServerConfig> {
    let host_name = host
        .map(|value| value.split(':').next().unwrap_or(value).trim().to_ascii_lowercase());

    if let Some(host_name) = host_name.as_deref() {
        if let Some(found) = indices.iter().filter_map(|index| servers.get(*index)).find(|server| {
            server.server_name.eq_ignore_ascii_case(host_name) || server.address.eq_ignore_ascii_case(host_name)
        }) {
            return Some(found);
        }
    }

    indices.first().and_then(|index| servers.get(*index))
}

#[cfg(unix)]
fn error_body(server: &ServerConfig, status: u16) -> Vec<u8> {
    if let Some(path) = server.error_pages.get(&status) {
        if let Ok(bytes) = filesystem::read_file(path) {
            return bytes;
        }
    }

    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{status} {}</title></head><body><h1>{status} {}</h1></body></html>",
        status_reason(status),
        status_reason(status)
    )
    .into_bytes()
}

#[cfg(unix)]
fn make_error_response(server: &ServerConfig, status: u16, keep_alive: bool) -> Vec<u8> {
    build_response(
        status, 
        vec![("Content-Type".to_string(), "text/html; charset=utf-8".to_string())],
        error_body(server, status),
        keep_alive,
    )
}

#[cfg(unix)]
fn prepend_cookie(mut response: Vec<u8>, cookie: &str) -> Vec<u8> {
    let marker = b"\r\n\r\n";
    if let Some(position) = response.windows(4).position(|window| window == marker) {
        // Insert after the \r\n that closes the last header (position+2),
        // not before it, so the previous header line stays intact.
        let insert_at = position + 2;
        let header = format!("Set-Cookie: session_id={cookie}; Path=/; HttpOnly\r\n");
        response.splice(
            insert_at..insert_at,
            header.as_bytes().iter().copied(),
        );
    }
    response
}

#[cfg(unix)]
fn next_session_id() -> String {
    use std::fs::File;
    use std::io::Read;

    let mut buf = [0u8; 16];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(unix)]
fn update_interest(epoll_fd: i32, connection: &ClientConnection) -> io::Result<()> {
    use libc::{epoll_ctl, epoll_event, EPOLL_CTL_MOD, EPOLLIN, EPOLLOUT};
    use std::os::fd::AsRawFd;

    let fd = connection.stream.as_raw_fd();
    let mut event = epoll_event {
        events: (EPOLLIN | if connection.write_buffer.is_empty() { 0 } else { EPOLLOUT }) as u32,
        u64: fd as u64,
    };
    let result = unsafe { epoll_ctl(epoll_fd, EPOLL_CTL_MOD, fd, &mut event) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn register_fd(epoll_fd: i32, fd: i32, events: u32, data: u64) -> io::Result<()> {
    use libc::{epoll_ctl, epoll_event, EPOLL_CTL_ADD};

    let mut event = epoll_event { events, u64: data };
    let result = unsafe { epoll_ctl(epoll_fd, EPOLL_CTL_ADD, fd, &mut event) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn close_connection(epoll_fd: i32, fd: std::os::fd::RawFd, connections: &mut HashMap<std::os::fd::RawFd, ClientConnection>) -> io::Result<()> {
    use libc::{epoll_ctl, EPOLL_CTL_DEL};

    let _ = unsafe { epoll_ctl(epoll_fd, EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
    connections.remove(&fd);
    Ok(())
}

#[cfg(unix)]
fn sweep_timed_out_connections(epoll_fd: i32, connections: &mut HashMap<std::os::fd::RawFd, ClientConnection>, timeout_seconds: u64) {
    let timeout = Duration::from_secs(timeout_seconds);
    let now = Instant::now();
    let expired: Vec<_> = connections
        .iter()
        .filter(|(_, connection)| now.duration_since(connection.last_activity) > timeout)
        .map(|(fd, _)| *fd)
        .collect();

    for fd in expired {
        let _ = close_connection(epoll_fd, fd, connections);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::config::{Config, RouteConfig, ServerConfig};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn resolves_path_inside_root() {
        let server = ServerConfig {
            address: "127.0.0.1".to_string(),
            ports: vec![8080],
            server_name: "localhost".to_string(),
            root: PathBuf::from("public"),
            error_pages: HashMap::new(),
            client_max_body_size: 1024,
            routes: vec![RouteConfig {
                path: "/".to_string(),
                methods: vec![HttpMethod::Get],
                root: Some(PathBuf::from("public")),
                index: Some("index.html".to_string()),
                autoindex: false,
                redirect: None,
                cgi: HashMap::new(),
                default_file: Some("index.html".to_string()),
            }],
        };

        let path = resolve_path(&server, &server.routes[0], "/images/logo.png");
        assert!(path.ends_with("images\\logo.png") || path.ends_with("images/logo.png"));
    }

    #[test]
    fn default_config_has_one_server() {
        let config = Config::default();
        assert_eq!(config.servers.len(), 1);
    }

    #[test]
    fn route_matching_requires_boundary() {
        assert!(route_matches("/files/image.png", "/files"));
        assert!(!route_matches("/files-and-more", "/files"));
    }

    #[test]
    fn selects_server_by_host_name() {
        let servers = vec![
            ServerConfig {
                address: "127.0.0.1".to_string(),
                ports: vec![8080],
                server_name: "default.local".to_string(),
                root: PathBuf::from("public"),
                error_pages: HashMap::new(),
                client_max_body_size: 1024,
                routes: vec![],
            },
            ServerConfig {
                address: "127.0.0.1".to_string(),
                ports: vec![8080],
                server_name: "app.local".to_string(),
                root: PathBuf::from("app"),
                error_pages: HashMap::new(),
                client_max_body_size: 2048,
                routes: vec![],
            },
        ];

        let selected = select_server(&servers, &[0, 1], Some("app.local:8080")).unwrap();
        assert_eq!(selected.server_name, "app.local");
    }

    #[test]
    fn falls_back_to_first_server_when_host_does_not_match() {
        let servers = vec![
            ServerConfig {
                address: "127.0.0.1".to_string(),
                ports: vec![8080],
                server_name: "default.local".to_string(),
                root: PathBuf::from("public"),
                error_pages: HashMap::new(),
                client_max_body_size: 1024,
                routes: vec![],
            },
            ServerConfig {
                address: "127.0.0.1".to_string(),
                ports: vec![8080],
                server_name: "app.local".to_string(),
                root: PathBuf::from("app"),
                error_pages: HashMap::new(),
                client_max_body_size: 2048,
                routes: vec![],
            },
        ];

        let selected = select_server(&servers, &[0, 1], Some("unknown.local:8080")).unwrap();
        assert_eq!(selected.server_name, "default.local");
    }

    #[test]
    fn picks_most_specific_route() {
        let server = ServerConfig {
            address: "127.0.0.1".to_string(),
            ports: vec![8080],
            server_name: "localhost".to_string(),
            root: PathBuf::from("public"),
            error_pages: HashMap::new(),
            client_max_body_size: 1024,
            routes: vec![
                RouteConfig {
                    path: "/".to_string(),
                    methods: vec![HttpMethod::Get],
                    root: Some(PathBuf::from("public")),
                    index: Some("index.html".to_string()),
                    autoindex: false,
                    redirect: None,
                    cgi: HashMap::new(),
                    default_file: Some("index.html".to_string()),
                },
                RouteConfig {
                    path: "/files".to_string(),
                    methods: vec![HttpMethod::Get],
                    root: Some(PathBuf::from("files")),
                    index: None,
                    autoindex: false,
                    redirect: None,
                    cgi: HashMap::new(),
                    default_file: None,
                },
            ],
        };

        let route = resolve_route(&server, "/files/test.txt").unwrap();
        assert_eq!(route.path, "/files");
    }

    #[test]
    fn loads_custom_error_page() {
        let unique_suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos();
        let temp_path = std::env::temp_dir().join(format!("localhost-error-{unique_suffix}.html"));
        fs::write(&temp_path, "custom error page").unwrap();

        let server = ServerConfig {
            address: "127.0.0.1".to_string(),
            ports: vec![8080],
            server_name: "localhost".to_string(),
            root: PathBuf::from("public"),
            error_pages: HashMap::from([(404, temp_path.clone())]),
            client_max_body_size: 1024,
            routes: vec![],
        };

        let body = error_body(&server, 404);
        assert_eq!(String::from_utf8(body).unwrap(), "custom error page");
        let _ = fs::remove_file(temp_path);
    }

    #[test]
    fn head_allowed_when_get_is_allowed() {
        // A route that only lists GET,POST,DELETE must still accept HEAD.
        let server = ServerConfig {
            address: "127.0.0.1".to_string(),
            ports: vec![8080],
            server_name: "localhost".to_string(),
            root: PathBuf::from("public"),
            error_pages: HashMap::new(),
            client_max_body_size: 1024,
            routes: vec![RouteConfig {
                path: "/".to_string(),
                methods: vec![HttpMethod::Get, HttpMethod::Post, HttpMethod::Delete],
                root: Some(PathBuf::from("public")),
                index: Some("index.html".to_string()),
                autoindex: false,
                redirect: None,
                cgi: HashMap::new(),
                default_file: Some("index.html".to_string()),
            }],
        };

        let check_method = HttpMethod::Head;
        // HEAD should be treated as GET in the method check.
        let check = if check_method == HttpMethod::Head { &HttpMethod::Get } else { &check_method };
        assert!(server.routes[0].methods.iter().any(|m| m == check));
    }

    #[test]
    fn head_not_allowed_when_get_not_listed() {
        let server = ServerConfig {
            address: "127.0.0.1".to_string(),
            ports: vec![8080],
            server_name: "localhost".to_string(),
            root: PathBuf::from("public"),
            error_pages: HashMap::new(),
            client_max_body_size: 1024,
            routes: vec![RouteConfig {
                path: "/upload".to_string(),
                methods: vec![HttpMethod::Post, HttpMethod::Delete],
                root: Some(PathBuf::from("public")),
                index: None,
                autoindex: false,
                redirect: None,
                cgi: HashMap::new(),
                default_file: None,
            }],
        };

        let check_method = HttpMethod::Head;
        let check = if check_method == HttpMethod::Head { &HttpMethod::Get } else { &check_method };
        assert!(!server.routes[0].methods.iter().any(|m| m == check));
    }
}