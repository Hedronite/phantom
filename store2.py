import io

p = "/Users/abdul-qadir/Projects/w22-g2a/crates/phantom-fractal/src/edit/mod.rs"
t = io.open(p, encoding="utf-8").read()


def sub(old, new, count=1):
    global t
    if t.count(old) != count:
        raise SystemExit("%r found %d (want %d)" % (old[:60], t.count(old), count))
    t = t.replace(old, new)


# `group` no longer needs the store.
sub(
    """fn group(
    root: &Path,
    store: &Store,
    changes: &[plan::Change],
) -> Result<Vec<plan::Planned>, Failure> {""",
    """fn group(root: &Path, changes: &[plan::Change]) -> Result<Vec<plan::Planned>, Failure> {""",
)
sub("    group(root, store, &changes)", "    group(root, &changes)")

# The unit helper no longer takes a store.
sub(
    """    fn two_plans(root: &Path, store: &phantom_fractal_store::Store) -> Vec<plan::Planned> {""",
    """    fn two_plans(root: &Path) -> Vec<plan::Planned> {""",
)
sub("        let plans = two_plans(root, &store);", "        let plans = two_plans(root);")

# The preview test plans a file without a store too.
sub(
    """        let plans = vec![plan::plan_file(
            root,
            &store,
            "src/one.rs",""",
    """        let plans = vec![plan::plan_file(
            root,
            "src/one.rs",""",
)

io.open(p, "w", encoding="utf-8", newline="").write(t)
print("unused stores removed")
