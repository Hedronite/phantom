//! TypeScript / TSX extractor and driver (W18 G2a).

pub mod driver;
mod module_resolve;
mod resolve;
mod extract;
pub mod jsonc;
mod package_json;
mod tsconfig;

pub use resolve::TsResolver;
pub use extract::TsLanguage;
pub use package_json::{PackageJson, parse_package_json};
pub use tsconfig::{TsProgram, load_tsconfig_program};

#[cfg(test)]
mod mutation_tests;
