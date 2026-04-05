use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::http::HttpMethod;

#[derive(Debug, Clone)]
pub struct Config {
    pub servers: Vec<ServerConfig>,
    pub timeout_seconds: u64,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub address: String,
    pub ports: Vec<u16>,
    pub server_name: String,
    pub root: PathBuf,
    pub error_pages: HashMap<u16, PathBuf>,
    pub client_max_body_size: usize,
    pub routes: Vec<RouteConfig>,
}

#[derive(Debug, Clone)]
pub struct RouteConfig {
    pub path: String,
    pub methods: Vec<HttpMethod>,
    pub root: Option<PathBuf>,
    pub index: Option<String>,
    pub autoindex: bool,
    pub redirect: Option<String>,
    pub cgi: HashMap<String, String>,
    pub default_file: Option<String>,
}

impl Config {
    pub fn load(path: Option<&Path>) -> io::Result<Self> {
        match path {
            Some(path) if path.exists() => Self::from_file(path),
            _ => Ok(Self::default()),
        }
    }

    pub fn from_file(path: &Path) -> io::Result<Self> {
        let content = fs::read_to_string(path)?;
        parse_config(&content)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            servers: vec![ServerConfig {
                address: "127.0.0.1".to_string(),
                ports: vec![8080],
                server_name: "localhost".to_string(),
                root: PathBuf::from("public"),
                error_pages: HashMap::new(),
                client_max_body_size: 1_048_576,
                routes: vec![RouteConfig {
                    path: "/".to_string(),
                    methods: vec![HttpMethod::Get, HttpMethod::Post, HttpMethod::Delete],
                    root: Some(PathBuf::from("public")),
                    index: Some("index.html".to_string()),
                    autoindex: false,
                    redirect: None,
                    cgi: HashMap::from([(".py".to_string(), "python3".to_string())]),
                    default_file: Some("index.html".to_string()),
                }],
            }],
            timeout_seconds: 10,
        }
    }
}

impl ServerConfig {
    fn new() -> Self {
        Self {
            address: "127.0.0.1".to_string(),
            ports: Vec::new(),
            server_name: "localhost".to_string(),
            root: PathBuf::from("public"),
            error_pages: HashMap::new(),
            client_max_body_size: 1_048_576,
            routes: Vec::new(),
        }
    }
}

impl RouteConfig {
    fn new(path: String) -> Self {
        Self {
            path,
            methods: vec![HttpMethod::Get],
            root: None,
            index: None,
            autoindex: false,
            redirect: None,
            cgi: HashMap::new(),
            default_file: None,
        }
    }
}

fn parse_config(content: &str) -> io::Result<Config> {
    let mut config = Config {
        servers: Vec::new(),
        timeout_seconds: 10,
    };

    let mut current_server: Option<ServerConfig> = None;
    let mut current_route_index: Option<usize> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line == "[server]" {
            if let Some(server) = current_server.take() {
                config.servers.push(server);
            }
            current_server = Some(ServerConfig::new());
            current_route_index = None;
            continue;
        }

        if let Some(path) = line.strip_prefix("[route ") {
            let path = path.strip_suffix(']').ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid route section"))?;
            let path = path.trim();
            if path.is_empty() || !path.starts_with('/') {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid route path"));
            }
            let server = current_server.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "route outside server"))?;
            server.routes.push(RouteConfig::new(path.to_string()));
            current_route_index = Some(server.routes.len() - 1);
            continue;
        }

        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("invalid config line: {line}")))?;
        let key = key.trim();
        let value = value.trim();

        if let Some(server) = current_server.as_mut() {
            if let Some(route_index) = current_route_index {
                let route = server.routes.get_mut(route_index).unwrap();
                apply_route_key(route, key, value)?;
            } else {
                apply_server_key(server, key, value)?;
            }
        } else if key == "timeout_seconds" {
            config.timeout_seconds = value.parse().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid timeout"))?;
        } else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "server section expected"));
        }
    }

    if let Some(server) = current_server.take() {
        validate_server(&server)?;
        config.servers.push(server);
    }

    for server in &config.servers {
        validate_server(server)?;
    }

    if config.servers.is_empty() {
        config = Config::default();
    }

    Ok(config)
}

fn validate_server(server: &ServerConfig) -> io::Result<()> {
    if server.ports.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "server requires at least one port"));
    }

    for route in &server.routes {
        if !route.path.starts_with('/') {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "route paths must start with /"));
        }
    }

    Ok(())
}

fn apply_server_key(server: &mut ServerConfig, key: &str, value: &str) -> io::Result<()> {
    match key {
        "address" | "server_address" | "host" => server.address = value.to_string(),
        "ports" | "port" | "listen" => {
            server.ports = value
                .split(',')
                .map(|part| part.trim().parse::<u16>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid ports"))?;
        }
        "server_name" => server.server_name = value.to_string(),
        "root" => server.root = PathBuf::from(value),
        "client_max_body_size" | "max_body_size" | "body_limit" => {
            server.client_max_body_size = value.parse().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid client_max_body_size"))?;
        }
        key if key.starts_with("error_page_") => {
            let code = key.trim_start_matches("error_page_").parse::<u16>().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid error code"))?;
            server.error_pages.insert(code, PathBuf::from(value));
        }
        _ => {}
    }
    Ok(())
}

fn apply_route_key(route: &mut RouteConfig, key: &str, value: &str) -> io::Result<()> {
    match key {
        "methods" | "accepted_methods" => {
            route.methods = value
                .split(',')
                .map(|part| HttpMethod::parse(part.trim()))
                .collect();
        }
        "root" => route.root = Some(PathBuf::from(value)),
        "index" => route.index = Some(value.to_string()),
        "default_file" => route.default_file = Some(value.to_string()),
        "autoindex" => route.autoindex = matches!(value, "on" | "true" | "1"),
        "redirect" | "redirection" => route.redirect = Some(value.to_string()),
        key if key.starts_with("cgi_") => {
            let extension = key.trim_start_matches("cgi_");
            route.cgi.insert(extension.to_string(), value.to_string());
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn parses_default_config_when_empty() {
        let config = parse_config("").unwrap();
        assert!(!config.servers.is_empty());
    }

    #[test]
    fn accepts_alias_keys() {
        let config = parse_config(
            r#"
            [server]
            server_address=0.0.0.0
            port=8081,8082
            body_limit=4096

            [route /files]
            accepted_methods=GET,POST
            default_file=index.html
            redirection=/new
            "#,
        )
        .unwrap();

        let server = &config.servers[0];
        assert_eq!(server.address, "0.0.0.0");
        assert_eq!(server.ports, vec![8081, 8082]);
        assert_eq!(server.client_max_body_size, 4096);
        let route = &server.routes[0];
        assert_eq!(route.path, "/files");
        assert_eq!(route.methods.len(), 2);
        assert_eq!(route.default_file.as_deref(), Some("index.html"));
        assert_eq!(route.redirect.as_deref(), Some("/new"));
    }

    #[test]
    fn loads_example_config_file() {
        let config = Config::from_file(Path::new("config/example.conf")).unwrap();
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.servers[0].ports, vec![8080, 8081]);
        assert_eq!(config.servers[0].routes[0].default_file.as_deref(), Some("index.html"));
    }

    #[test]
    fn rejects_route_without_leading_slash() {
        let error = parse_config(
            r#"
            [server]
            ports=8080

            [route files]
            methods=GET
            "#,
        )
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_server_without_ports() {
        let error = parse_config(
            r#"
            [server]
            server_name=localhost
            "#,
        )
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}