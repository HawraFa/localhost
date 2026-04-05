use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

pub fn sanitize_join(base: &Path, request_path: &str) -> PathBuf {
    let mut result = PathBuf::from(base);
    for component in Path::new(request_path).components() {
        match component {
            Component::Normal(value) => result.push(value),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                result.pop();
            }
        }
    }
    result
}

pub fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    fs::read(path)
}

pub fn write_file(path: &Path, body: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, body)
}

pub fn remove_path(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

pub fn autoindex_html(path: &Path, uri: &str) -> io::Result<Vec<u8>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let display = if entry.path().is_dir() {
            format!("{name}/")
        } else {
            name
        };
        entries.push(format!("<li><a href=\"{uri}{display}\">{display}</a></li>"));
    }

    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Index of {uri}</title></head><body><h1>Index of {uri}</h1><ul>{}</ul></body></html>",
        entries.join("")
    );
    Ok(html.into_bytes())
}

pub fn guess_content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()).unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}