use std::path::PathBuf;

use localhost::config::Config;
use localhost::server;

fn main() {
    let config_path = std::env::args().nth(1).map(PathBuf::from);

    match Config::load(config_path.as_deref()).and_then(server::run) {
        Ok(()) => {}
        Err(error) => {
            eprintln!("localhost: {error}");
            std::process::exit(1);
        }
    }
}
