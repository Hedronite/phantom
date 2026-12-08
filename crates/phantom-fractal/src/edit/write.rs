//! The bytes an edit touches: the guards before it, and the atomic write
//! that lands it (SPEC-w22 G2a, probes G2-4 and G2-9..G2-14).
//!
//! A file is opened only under the canonical indexed root, never through a
//! symlink, and only when it is a regular UTF-8 file whose bytes are still
//! the ones the index stored. A write goes to a same-directory temporary
//! file, is flushed to the disk, and is renamed over the target, so a
//! reader sees the old bytes or the new ones and never a half file. The
//! mode the file had is the mode it keeps.
//!
//! The fault hook is a process-local counter, not an environment variable:
//! tests arm it to fail file *n*, and no production path reads it.

use std::cell::Cell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use phantom_fractal_extract::is_secret;
use phantom_fractal_proto::ErrorKind;

use crate::ops::Failure;

thread_local! {
    /// The one file whose next write the hook fails, counted from one, or
    /// zero when it is not armed.
    ///
    /// It is per thread because `cargo test` runs a binary's tests on
    /// parallel threads in one process: a process-wide count let two test
    /// cases arm and consume each other's fault.
    static FAULT_AT: Cell<usize> = const { Cell::new(0) };
}

/// Arms the hook: write number `nth` of this edit fails, and every write
/// before it succeeds. Test builds only, so no production path can set it.
#[cfg(test)]
pub(crate) fn arm_fault(nth: usize) {
    FAULT_AT.with(|fault| fault.set(nth));
}

/// Counts one write attempt and answers whether the hook fails it.
fn fault_now() -> bool {
    FAULT_AT.with(|fault| {
        let armed = fault.get();
        if armed == 0 {
            return false;
        }
        let remaining = armed.saturating_sub(1);
        fault.set(remaining);
        remaining == 0
    })
}

/// Where an edited file's bytes stand.
#[derive(Debug)]
pub(crate) struct Source {
    /// The path the index knows.
    pub(crate) path: PathBuf,
    /// The bytes on disk, as read; the guards refused a file that is not
    /// UTF-8, so these are also the file's text.
    pub(crate) bytes: Vec<u8>,
    /// The mode to keep.
    pub(crate) mode: u32,
    /// The device the file sat on at the read.
    pub(crate) dev: u64,
    /// The inode it had at the read.
    pub(crate) ino: u64,
    /// The file's line ending.
    pub(crate) ending: LineEnding,
}

/// The `path:line` guards every edit runs before it plans anything: a
/// source text that is UTF-8, under the root, outside `.git`, and not a
/// secret.
pub(crate) fn read_source(root: &Path, rel_path: &str) -> Result<Source, Failure> {
    refuse_repo_path(rel_path)?;
    refuse_link(root, rel_path)?;
    let path = resolve_under(root, rel_path)?;
    let meta = regular_file(&path, rel_path)?;
    let (bytes, ending) = read_text(&path, rel_path)?;
    Ok(Source {
        path,
        ending,
        bytes,
        mode: mode_of(&meta),
        dev: dev_of(&meta),
        ino: ino_of(&meta),
    })
}

/// The bytes of a UTF-8 file, and the line ending it uses.
fn read_text(path: &Path, rel_path: &str) -> Result<(Vec<u8>, LineEnding), Failure> {
    let bytes = read_nofollow(path).map_err(|_| no_file(rel_path))?;
    let ending = std::str::from_utf8(&bytes)
        .map(LineEnding::of)
        .map_err(|_| refuse_path(rel_path, "is not UTF-8"))?;
    Ok((bytes, ending))
}

/// The bytes of a regular file, opened with `O_NOFOLLOW` where the
/// platform has it, so the handle is the file that was checked and not
/// whatever a link may have swapped in.
pub(crate) fn read_nofollow(path: &Path) -> io::Result<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nofollow_flag());
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut file, &mut bytes)?;
    Ok(bytes)
}

/// Refuses a path an edit may not touch: a `.git` entry or a secret.
pub(crate) fn refuse_repo_path(rel_path: &str) -> Result<(), Failure> {
    let lower = rel_path.to_ascii_lowercase();
    if lower == ".git" || lower.starts_with(".git/") {
        return Err(refuse_path(rel_path, "is under .git"));
    }
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    if is_secret(name) {
        return Err(refuse_path(rel_path, "is a secret"));
    }
    Ok(())
}

/// The metadata of a regular file, refusing a symlink or a directory.
fn regular_file(path: &Path, rel_path: &str) -> Result<fs::Metadata, Failure> {
    let meta = fs::symlink_metadata(path).map_err(|_| no_file(rel_path))?;
    if meta.file_type().is_symlink() {
        return Err(refuse_path(rel_path, "is a symlink"));
    }
    if !meta.is_file() {
        return Err(refuse_path(rel_path, "is not a regular file"));
    }
    Ok(meta)
}

/// The one refusal a path with no file gets.
fn no_file(rel_path: &str) -> Failure {
    Failure::new(ErrorKind::NotFound, format!("no file {rel_path}"))
}

/// Refuses a target that is itself a symlink, before anything follows it.
/// A link is checked where the index names it, so a link inside the root
/// cannot pass by canonicalizing to a file that is real.
fn refuse_link(root: &Path, rel_path: &str) -> Result<(), Failure> {
    let mut walked = root.to_path_buf();
    for part in rel_path.split('/') {
        if part.is_empty() {
            continue;
        }
        walked.push(part);
        match fs::symlink_metadata(&walked) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refuse_path(rel_path, "is a symlink"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// `rel_path` under `root`, canonicalized, refused when it escapes.
fn resolve_under(root: &Path, rel_path: &str) -> Result<PathBuf, Failure> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.split('/').any(|part| part == "..")
    {
        return Err(refuse_path(rel_path, "is not under the root"));
    }
    let path = root.join(rel_path);
    match path.canonicalize() {
        Ok(path) if path.starts_with(root) => Ok(path),
        _ => Err(refuse_path(rel_path, "is not under the root")),
    }
}

/// One refusal, with the kind every path guard uses.
pub(crate) fn refuse_path(rel_path: &str, why: &str) -> Failure {
    Failure::new(ErrorKind::Usage, format!("{rel_path} {why}"))
}

/// The mode of `meta`, or `0644` where the platform has none.
fn mode_of(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0o644
    }
}

/// The device of `meta`, or zero where the platform has none.
fn dev_of(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

/// The inode of `meta`, or zero where the platform has none.
fn ino_of(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

/// The line ending a file uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineEnding {
    /// `\n` only.
    Lf,
    /// `\r\n`.
    Crlf,
}

impl LineEnding {
    /// The ending `text` uses, CRLF when it has any.
    pub(crate) fn of(text: &str) -> Self {
        if text.contains("\r\n") {
            Self::Crlf
        } else {
            Self::Lf
        }
    }

    /// The word a checkpoint records.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "lf",
            Self::Crlf => "crlf",
        }
    }

    /// The bytes an ending puts at a line boundary.
    fn bytes(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }

    /// Rewrites `body` to this ending, so an edit never mixes the two and
    /// never doubles a carriage return.
    pub(crate) fn normalize(self, body: &str) -> String {
        let plain = body.replace("\r\n", "\n");
        match self {
            Self::Lf => plain,
            Self::Crlf => plain.replace('\n', "\r\n"),
        }
    }

    /// The separator an insert-after puts before its body: this ending,
    /// unless the body already starts with one.
    pub(crate) fn insert_prefix(self, body: &str) -> &'static str {
        if body.starts_with('\n') || body.starts_with("\r\n") {
            ""
        } else {
            self.bytes()
        }
    }
}

/// The hex digest of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Writes `bytes` over `path`, keeping `mode`, and refuses when the file
/// is gone, is a symlink, or is no longer the inode that was checked.
pub(crate) fn write_atomic(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    dev: u64,
    ino: u64,
) -> Result<(), Failure> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned();
    if fault_now() {
        return Err(Failure::new(
            ErrorKind::Usage,
            format!("{name} failed its write"),
        ));
    }
    check_target(path, dev, ino, &name)?;
    let temp = sibling(path);
    if let Err(failure) = write_temp(&temp, bytes, mode, &name) {
        fs::remove_file(&temp).ok();
        return Err(failure);
    }
    if let Err(error) = fs::rename(&temp, path) {
        fs::remove_file(&temp).ok();
        return Err(Failure::new(
            ErrorKind::Usage,
            format!("{name} could not be replaced: {error}"),
        ));
    }
    Ok(())
}

/// The device and inode of a path, read without following a symlink.
pub(crate) fn identity(path: &Path) -> Result<(u64, u64), Failure> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| Failure::new(ErrorKind::NotFound, "the file is gone after the write"))?;
    Ok((dev_of(&meta), ino_of(&meta)))
}

/// Refuses a target that is gone, is a symlink, or moved to another inode.
fn check_target(path: &Path, dev: u64, ino: u64, name: &str) -> Result<(), Failure> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| Failure::new(ErrorKind::NotFound, format!("{name} is gone")))?;
    if meta.file_type().is_symlink() {
        return Err(Failure::new(
            ErrorKind::Usage,
            format!("{name} is a symlink"),
        ));
    }
    if dev_of(&meta) != dev || ino_of(&meta) != ino {
        return Err(Failure::new(
            ErrorKind::Usage,
            format!("{name} is no longer the file that was checked"),
        ));
    }
    Ok(())
}

/// A temporary path beside `path`, so the rename stays on one filesystem.
fn sibling(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".phantom-{}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// Writes `bytes` to `temp` with `mode`, creating it exclusively, and
/// flushes them to the disk.
fn write_temp(temp: &Path, bytes: &[u8], mode: u32, name: &str) -> Result<(), Failure> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode).custom_flags(nofollow_flag());
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    let fail = |error: io::Error| {
        Failure::new(
            ErrorKind::Usage,
            format!("{name} could not be written: {error}"),
        )
    };
    let mut file = options.open(temp).map_err(fail)?;
    io::Write::write_all(&mut file, bytes).map_err(fail)?;
    file.sync_all().map_err(fail)
}

/// `O_NOFOLLOW`, the header's number per target: macOS numbers it
/// `0x0100`, and Linux numbers it `0o400000` on both pinned architectures.
#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
))]
const fn nofollow_flag() -> i32 {
    #[cfg(target_os = "macos")]
    {
        0x0100
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        0o400000
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        0o100000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path under `.git` and a secret are both refused before any file
    /// is read.
    #[test]
    fn repo_paths_outside_the_edit_surface_are_refused() {
        for path in [
            ".git/config",
            ".git",
            ".env",
            "src/.env.local",
            "sub/id_rsa",
        ] {
            let refused = refuse_repo_path(path);
            assert!(refused.is_err(), "{path} must be refused");
        }
        let allowed = refuse_repo_path("src/lib.rs");
        assert!(allowed.is_ok(), "a source file is editable");
    }

    /// A target that is gone, is a symlink, or moved to another inode is
    /// refused, and a path that escapes the root never resolves.
    #[test]
    fn a_changed_target_and_an_escaping_path_are_refused() {
        let scratch =
            std::env::temp_dir().join(format!("phantom-edit-target-{}", std::process::id()));
        fs::create_dir_all(&scratch).expect("root");
        let root = scratch.canonicalize().expect("canonical root");
        let file = root.join("a.rs");
        fs::write(&file, "pub fn a() {}\n").expect("write");
        let meta = fs::symlink_metadata(&file).expect("meta");
        let (dev, ino) = (dev_of(&meta), ino_of(&meta));
        assert!(check_target(&file, dev, ino, "a.rs").is_ok());
        assert!(check_target(&file, dev, ino.wrapping_add(1), "a.rs").is_err());
        assert!(check_target(&root.join("gone.rs"), dev, ino, "gone.rs").is_err());
        assert!(resolve_under(&root, "../a.rs").is_err());
        assert!(resolve_under(&root, "/etc/hostname").is_err());
        // A path that climbs and comes back is still refused by the text,
        // though it would resolve inside the root.
        assert!(resolve_under(&root, "sub/../a.rs").is_err());
        assert!(resolve_under(&root, "").is_err());
        assert!(resolve_under(&root, "a.rs").is_ok());
        // A link inside the root that points outside it is refused by the
        // root check, which is why the canonical path is compared.
        #[cfg(unix)]
        {
            let outside =
                std::env::temp_dir().join(format!("phantom-edit-outside-{}", std::process::id()));
            fs::write(&outside, b"x").expect("outside");
            std::os::unix::fs::symlink(&outside, root.join("link.rs")).expect("link");
            assert!(
                resolve_under(&root, "link.rs").is_err(),
                "a link out of the root is refused"
            );
            fs::remove_file(&outside).ok();
        }
        fs::create_dir_all(root.join("sub")).expect("sub");
        assert!(
            resolve_under(&root, "sub/../a.rs").is_err(),
            "a path that climbs is refused even when it lands inside"
        );
        fs::remove_dir_all(&root).ok();
    }

    /// The hook fails exactly the write it was armed for, and only once.
    #[test]
    fn the_fault_hook_fails_the_nth_write() {
        arm_fault(2);
        assert!(!fault_now(), "the first write succeeds");
        assert!(fault_now(), "the second write fails");
        assert!(!fault_now(), "the hook disarms itself");
    }

    /// A body is rewritten to the file's ending, and an insert gets the
    /// file's separator unless it already carries one.
    #[test]
    fn a_body_takes_the_file_line_ending() {
        let crlf = LineEnding::of("a\r\nb\r\n");
        assert_eq!(crlf.normalize("x\ny"), "x\r\ny");
        assert_eq!(crlf.normalize("x\r\ny"), "x\r\ny");
        assert_eq!(crlf.insert_prefix("z"), "\r\n");
        assert_eq!(crlf.insert_prefix("\nz"), "");
        let lf = LineEnding::of("a\nb\n");
        assert_eq!(lf.normalize("x\r\ny"), "x\ny");
        assert_eq!(lf.insert_prefix("z"), "\n");
        assert_eq!(lf.as_str(), "lf");
        assert_eq!(crlf.as_str(), "crlf");
    }
}

#[cfg(test)]
mod identity {
    use super::*;

    /// A file's mode and device are its own, not a constant.
    #[test]
    fn a_file_knows_its_own_identity() {
        let path = std::env::temp_dir().join(format!("phantom-write-id-{}", std::process::id()));
        fs::write(&path, b"x").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).expect("mode");
            let meta = fs::symlink_metadata(&path).expect("meta");
            use std::os::unix::fs::MetadataExt;
            assert_eq!(mode_of(&meta), 0o751, "the mode is the file's");
            assert_eq!(dev_of(&meta), meta.dev(), "the device is the file's");
            assert_eq!(ino_of(&meta), meta.ino(), "the inode is the file's");
        }
        #[cfg(not(unix))]
        {
            let meta = fs::symlink_metadata(&path).expect("meta");
            assert_eq!(mode_of(&meta), 0o644);
        }
        fs::remove_file(&path).ok();
    }
}

#[cfg(test)]
mod flags {
    use super::*;

    /// `O_NOFOLLOW` is the number the platform's header gives it.
    #[test]
    fn the_nofollow_flag_is_the_headers_number() {
        #[cfg(target_os = "macos")]
        assert_eq!(nofollow_flag(), 0x0100);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        assert_eq!(nofollow_flag(), 0o400000);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert_eq!(nofollow_flag(), 0o100000);
    }
}

#[cfg(test)]
mod branches {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    /// A fresh directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> std::io::Result<Self> {
            let path =
                std::env::temp_dir().join(format!("phantom-write-{label}-{}", std::process::id()));
            fs::remove_dir_all(&path).ok();
            fs::create_dir_all(&path)?;
            Ok(Self(path.canonicalize()?))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    /// A directory is not a regular file, and a symlink is not one either,
    /// so both are refused before any read.
    #[test]
    fn a_directory_and_a_link_are_not_regular_files() {
        let root = Scratch::new("regular").expect("scratch");
        fs::create_dir_all(root.path().join("dir")).expect("dir");
        let refused = regular_file(&root.path().join("dir"), "dir");
        assert!(refused.is_err(), "a directory is refused");
        // The refusal reaches the envelope, which is where a caller sees it.
        let (line, code) = crate::ops::envelope::<()>(Err(no_file("gone")));
        assert!(code != 0 && line.is_ok(), "a missing file fails the call");
        let real = root.path().join("real");
        fs::write(&real, b"x").expect("file");
        #[cfg(unix)]
        {
            let link = root.path().join("link");
            std::os::unix::fs::symlink(&real, &link).expect("link");
            assert!(regular_file(&link, "link").is_err(), "a link is refused");
            // The read behind the leaf guard refuses a link as well.
            assert!(read_nofollow(&link).is_err(), "the open refuses a link");
            // A path with an empty component is walked without complaint.
            assert!(refuse_link(root.path(), "src//real").is_ok());
        }
        assert!(
            read_nofollow(&root.path().join("dir")).is_err(),
            "a directory is not a file"
        );
    }

    /// A write whose temporary file cannot be made, and one whose target
    /// disappears, each answer a named failure.
    #[test]
    fn a_write_that_cannot_land_is_a_failure() {
        let root = Scratch::new("land").expect("scratch");
        let target = root.path().join("target.rs");
        fs::write(&target, b"before").expect("file");
        let (dev, ino) = identity(&target).ok().expect("identity");
        // Block the temporary name with a directory, so the exclusive
        // create fails.
        let mut temp = target.file_name().unwrap_or_default().to_os_string();
        temp.push(format!(".phantom-{}.tmp", std::process::id()));
        fs::create_dir_all(target.with_file_name(&temp)).expect("blocked");
        let refused = write_atomic(&target, b"after", 0o644, dev, ino);
        assert!(refused.is_err(), "a blocked temporary is a failure");
        fs::remove_dir_all(target.with_file_name(&temp)).ok();
        // A target that is gone is refused before the write.
        fs::remove_file(&target).expect("remove");
        assert!(
            write_atomic(&target, b"after", 0o644, dev, ino).is_err(),
            "a gone target is refused"
        );
        // And one that is now a link.
        #[cfg(unix)]
        {
            let elsewhere = root.path().join("elsewhere");
            fs::write(&elsewhere, b"elsewhere").expect("file");
            std::os::unix::fs::symlink(&elsewhere, &target).expect("link");
            let refused = write_atomic(&target, b"after", 0o644, dev, ino);
            assert!(refused.is_err(), "a link is refused");
        }
    }
}
