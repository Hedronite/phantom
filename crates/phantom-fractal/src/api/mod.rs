//! The HTTP API (`fract serve`) and its contract (`fract openapi`).
//!
//! One request per connection, `Connection: close`, HTTP/1.1 over a Unix
//! domain socket by default. Every route calls the same [`crate::ops`]
//! function the command line and the MCP server call, and answers with the
//! same envelope, so a client reads one contract on three surfaces. The
//! server keeps no state of its own: the index, the writer lock and the
//! data directory are the ones every other command uses.
//!
//! The socket is the authentication on Unix: its parent is `0700` and the
//! socket is `0600`. A loopback TCP listener is the exception, and it needs
//! a bearer token from `run/token` (`0600`, 32 random bytes in hex, written
//! once). The server refuses any other bind.
//!
//! Read routes are always on. `POST …/index` and `DELETE /v1/repos/{key}`
//! need `--allow-index`; the edit and checkpoint routes need
//! `--allow-edit`. A route whose flag is off is `403` with the envelope,
//! never an empty success.

mod config;
mod http;
mod openapi;
mod route;
mod server;
mod url;

use std::io::Write;
use std::process::ExitCode;

use crate::ops;

pub(crate) use config::ServeOptions;

/// Serves requests until the process is killed, or reports why it cannot
/// start.
pub(crate) fn serve(options: &ServeOptions) -> ExitCode {
    match server::run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            let (json, code) = ops::envelope::<()>(Err(failure));
            let _exit = emit(json);
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
    }
}

/// `fract openapi`: the contract, verbatim, and nothing else.
pub(crate) fn print_document() -> ExitCode {
    emit(Ok(openapi::document().to_owned()))
}

/// One stdout line. A closed stdout leaves nothing to report on, so the
/// failure is the exit code alone.
fn emit(json: Result<String, serde_json::Error>) -> ExitCode {
    match json {
        Ok(line) if writeln!(std::io::stdout().lock(), "{line}").is_ok() => ExitCode::SUCCESS,
        _ => ExitCode::from(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_prints_and_a_bad_one_does_not() {
        assert_eq!(emit(Ok("{}".to_owned())), ExitCode::SUCCESS);
        let broken = serde_json::from_str::<i32>("not json").map(|value| value.to_string());
        assert_eq!(emit(broken), ExitCode::from(1));
    }
}
