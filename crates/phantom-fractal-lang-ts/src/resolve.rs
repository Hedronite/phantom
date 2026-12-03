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

#[cfg(test)]
mod tests {
    use super::*;
    use phantom_fractal_lang::ResolveInput;

    #[test]
    fn name_and_empty_graph() {
        assert_eq!(TsResolver.name(), "ts");
        let (edges, counts) = TsResolver.resolve(&ResolveInput::default());
        assert!(edges.is_empty());
        assert_eq!(counts.unresolved, 0);
    }
}
