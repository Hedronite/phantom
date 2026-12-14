//! Where `serve` puts its socket and token, and the flags it honours.

use std::path::{Path, PathBuf};

/// The `serve` flags, already parsed by clap.
#[derive(Debug, Clone, Default)]
pub(crate) struct ServeOptions {
    /// A Unix socket to bind instead of the default one.
    pub(crate) socket: Option<PathBuf>,
    /// A loopback port to bind instead of a Unix socket.
    pub(crate) port: Option<u16>,
    /// Offer the routes that write the data directory.
    pub(crate) allow_index: bool,
    /// Offer the routes that write the tree.
    pub(crate) allow_edit: bool,
    /// The data directory this server reads and writes.
    pub(crate) data_dir: Option<PathBuf>,
}

/// The `<data>/run` directory: the socket and token live here.
pub(crate) fn run_dir(data_dir: Option<&Path>) -> PathBuf {
    data_dir
        .map_or_else(phantom_fractal_store::data_root, Path::to_path_buf)
        .join("run")
}

/// The socket `options` names, or the default one under `run`.
pub(crate) fn socket_path(options: &ServeOptions, run: &Path) -> PathBuf {
    options
        .socket
        .clone()
        .unwrap_or_else(|| run.join("api.sock"))
}

/// The bearer token file for a loopback listener.
pub(crate) fn token_path(run: &Path) -> PathBuf {
    run.join("token")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_directory_follows_the_data_directory() {
        assert_eq!(
            run_dir(Some(Path::new("/tmp/phantom-data"))),
            Path::new("/tmp/phantom-data/run")
        );
        let socket = socket_path(&ServeOptions::default(), Path::new("/tmp/data/run"));
        assert_eq!(socket, Path::new("/tmp/data/run/api.sock"));
        let named = ServeOptions {
            socket: Some(PathBuf::from("/tmp/s.sock")),
            ..ServeOptions::default()
        };
        assert_eq!(
            socket_path(&named, Path::new("/tmp/data/run")),
            Path::new("/tmp/s.sock")
        );
        assert_eq!(
            token_path(Path::new("/tmp/data/run")),
            Path::new("/tmp/data/run/token")
        );
    }

    #[test]
    fn the_options_default_to_nothing() {
        let options = ServeOptions::default();
        assert!(options.socket.is_none());
        assert!(options.port.is_none());
        assert!(!options.allow_index);
        assert!(!options.allow_edit);
        assert!(options.data_dir.is_none());
    }
}
