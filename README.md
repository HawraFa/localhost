# localhost

Rust HTTP server implementation for the `localhost` project.

## How To Run

This server currently runs on Unix-like systems because the core event loop uses `epoll`.
If you are on Windows, run it through WSL2 or another Linux environment.

1. Open a terminal in the project folder.
2. Make sure you have Rust installed.
3. Build and run the test suite:

```bash
cargo test
```

4. Start the server with the sample config:

```bash
cargo run -- config/example.conf
```

5. In another terminal, send a request to the server:

```bash
curl -v http://127.0.0.1:8080/
```

6. If you want to test another route or port, edit `config/example.conf` and rerun the server.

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