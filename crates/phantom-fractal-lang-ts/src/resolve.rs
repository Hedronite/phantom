//! Stub resolver: edges land in G2b.

use phantom_fractal_lang::{Edge, ResolveCounts, ResolveInput, Resolver};

#[derive(Debug, Default, Clone, Copy)]
pub struct TsResolver;

impl Resolver for TsResolver {
    fn name(&self) -> &'static str {
        "ts"
    }

    fn resolve(&self, _input: &ResolveInput) -> (Vec<Edge>, ResolveCounts) {
        (Vec::new(), ResolveCounts::default())
    }
}
