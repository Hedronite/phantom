#![allow(clippy::too_many_arguments, clippy::collapsible_if)]
//! TypeScript / TSX extractor and driver (W18 G2a).

mod ban_match;
pub mod driver;
mod extract;
pub mod jsonc;
pub mod module_resolve;
mod package_json;
mod resolve;
pub mod tsconfig;

pub use extract::TsLanguage;
pub use package_json::{PackageJson, parse_package_json};
pub use resolve::TsResolver;
pub use tsconfig::{TsProgram, load_tsconfig_program};

#[cfg(test)]
mod mutation_tests;
