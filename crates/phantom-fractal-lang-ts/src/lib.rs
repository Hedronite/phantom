//! TypeScript / TSX extractor and driver (W18 G2a).

mod driver;
mod extract;
pub mod jsonc;
mod package_json;
mod tsconfig;

pub use driver::{TsDriver, TsResolver};
pub use extract::TsLanguage;
pub use package_json::{PackageJson, parse_package_json};
pub use tsconfig::{TsProgram, load_tsconfig_program};

#[cfg(test)]
mod mutation_tests;
