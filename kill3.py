import io

W = "/Users/abdul-qadir/Projects/w22-g2a/crates/phantom-fractal/src/edit/write.rs"
t = io.open(W, encoding="utf-8").read()


def sub(old, new):
    global t
    if t.count(old) != 1:
        raise SystemExit("write: %r found %d" % (old[:70], t.count(old)))
    t = t.replace(old, new)


# One `open_new` for every platform, so its body is compiled here.
sub(
    '''/// Opens `path` for writing with `mode`, creating or truncating it.
#[cfg(unix)]
fn open_new(path: &Path, mode: u32) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
}

/// Opens `path` for writing, creating or truncating it. A platform with no
/// POSIX mode has nothing to apply, so the mode is unused there.
#[cfg(not(unix))]
fn open_new(path: &Path, mode: u32) -> io::Result<fs::File> {
    let _ = mode;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}''',
    '''/// Opens `path` for writing with `mode`, creating or truncating it. A
/// platform with no POSIX mode has nothing to apply.
fn open_new(path: &Path, mode: u32) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    options.open(path)
}''',
)

# The identity test compares against the file's own numbers, and the flag is
# its header value.
sub(
    '''            assert_eq!(mode_of(&meta), 0o751, "the mode is the file's");
            assert_ne!(dev_of(&meta), 0, "a file has a device");
            assert_ne!(ino_of(&meta), 0, "a file has an inode");
        }
        #[cfg(not(unix))]
        {
            let meta = fs::symlink_metadata(&path).expect("meta");
            assert_eq!(mode_of(&meta), 0o644);
        }''',
    '''            assert_eq!(mode_of(&meta), 0o751, "the mode is the file's");
            assert_eq!(dev_of(&meta), meta.dev(), "the device is the file's");
            assert_eq!(ino_of(&meta), meta.ino(), "the inode is the file's");
        }
        #[cfg(not(unix))]
        {
            let meta = fs::symlink_metadata(&path).expect("meta");
            assert_eq!(mode_of(&meta), 0o644);
        }''',
)

# The path test creates the directory a climb would return through.
sub(
    '''        assert!(resolve_under(&root, "a.rs").is_ok());
        fs::remove_dir_all(&root).ok();''',
    '''        assert!(resolve_under(&root, "a.rs").is_ok());
        fs::create_dir_all(root.join("sub")).expect("sub");
        assert!(
            resolve_under(&root, "sub/../a.rs").is_err(),
            "a path that climbs is refused even when it lands inside"
        );
        fs::remove_dir_all(&root).ok();''',
)

# The nofollow flag is the target's header number, not any number.
t += '''
#[cfg(test)]
mod flags {
    use super::*;

    /// `O_NOFOLLOW` is the number the platform's header gives it.
    #[test]
    fn the_nofollow_flag_is_the_headers_number() {
        #[cfg(target_os = "macos")]
        assert_eq!(nofollow_flag(), 0x0100);
        #[cfg(target_os = "linux")]
        assert_eq!(nofollow_flag(), 0o400000);
    }
}
'''
io.open(W, "w", encoding="utf-8", newline="").write(t)
print("write fixes applied")

# checkpoint.rs: prove a prune deletes the directory, and the guard matters.
C = "/Users/abdul-qadir/Projects/w22-g2a/crates/phantom-fractal/src/edit/checkpoint.rs"
t = io.open(C, encoding="utf-8").read()
OLD = """        let pruned = prune(&root, 10, 1, now).expect("prune");
        assert_eq!(pruned.removed, 1, "only the two-day-old checkpoint goes");
        assert_eq!(pruned.kept, 3);"""
NEW = """        let pruned = prune(&root, 10, 1, now).expect("prune");
        assert_eq!(pruned.removed, 1, "only the two-day-old checkpoint goes");
        assert_eq!(pruned.kept, 3);
        assert_eq!(list(&root).len(), 3, "the directory is gone, not just counted");
        assert!(!root.join("cp-4").exists(), "the dropped id left nothing");"""
if t.count(OLD) != 1:
    raise SystemExit("prune assertions found %d" % t.count(OLD))
t = t.replace(OLD, NEW)
io.open(C, "w", encoding="utf-8", newline="").write(t)
print("prune assertions tightened")
