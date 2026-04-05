# localhost

Rust HTTP server implementation for the `localhost` project.

## Configuration format

The parser accepts a simple INI-like syntax with aliases for the required fields:

```ini
[server]
server_address=127.0.0.1
ports=8080,8081
server_name=localhost
root=public
client_max_body_size=1048576
error_page_404=errors/404.html

[route /]
accepted_methods=GET,POST,DELETE
root=public
index=index.html
autoindex=off
cgi_.py=python3
default_file=index.html
```

If no config file is provided, the server falls back to a default `127.0.0.1:8080` setup.