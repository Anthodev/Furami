//! Explicit, version-pinned user installation. `load` and `install` do blocking
//! I/O and belong on a background worker; neither should be called for Off.

use sha2::{Digest, Sha256};
use std::env;
use std::ffi::{CStr, CString};
use std::fmt;
use std::fs::{File, Permissions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use url::Url;

const CACHE_DIR: &CStr = c"furami-rife";
const CURL: &str = "/usr/bin/curl";
const HELPER: &CStr = c"furami-rife-helper";
const MODEL_BIN: &CStr = c"flownet.bin";
const MODEL_PARAM: &CStr = c"flownet.param";
const MAX_HELPER_BYTES: u64 = 256 * 1024 * 1024;
const CONTENT_SEALS: libc::c_int =
    libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;

/// Immutable files whose bytes match the pinned release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRifeInstall(Arc<VerifiedRifeAssets>);

#[derive(Debug, PartialEq, Eq)]
struct VerifiedRifeAssets {
    helper: VerifiedAsset,
    param: VerifiedAsset,
    model: VerifiedAsset,
}

impl VerifiedRifeInstall {
    /// Borrowed for lavfi; retain this installation while the graph can be created.
    pub(super) fn raw_fds(&self) -> [RawFd; 3] {
        [
            self.0.helper.file.as_raw_fd(),
            self.0.param.file.as_raw_fd(),
            self.0.model.file.as_raw_fd(),
        ]
    }
}

#[derive(Debug)]
struct VerifiedAsset {
    file: File,
    identity: (u64, [u8; 32]),
}

impl PartialEq for VerifiedAsset {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

impl Eq for VerifiedAsset {}

#[derive(Debug)]
pub enum RifeInstallError {
    NoRelease,
    NoCacheHome,
    UnsafeCache,
    Integrity(&'static str),
    Download(&'static str),
    Io(io::Error),
}

impl fmt::Display for RifeInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRelease => f.write_str("No pinned RIFE helper is available for this build"),
            Self::NoCacheHome => f.write_str("No absolute user cache directory is available"),
            Self::UnsafeCache => f.write_str("RIFE cache is not a private, owned installation"),
            Self::Integrity(file) => write!(f, "RIFE integrity verification failed: {file}"),
            Self::Download(file) => write!(f, "RIFE download failed: {file}"),
            Self::Io(error) => write!(f, "RIFE cache or downloader I/O: {error}"),
        }
    }
}

impl std::error::Error for RifeInstallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for RifeInstallError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

type Result<T, E = RifeInstallError> = std::result::Result<T, E>;

#[derive(Clone, Copy)]
pub struct Asset {
    name: &'static CStr,
    url: &'static str,
    bytes: u64,
    sha256: [u8; 32],
    mode: u32,
}

impl Asset {
    fn label(self) -> &'static str {
        self.name.to_str().expect("ASCII asset name")
    }
}

pub struct Release {
    dir: CString,
    assets: [Asset; 3],
}

fn decode_sha(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let mut sha = [0; 32];
    for (out, &[high, low]) in sha.iter_mut().zip(hex.as_chunks::<2>().0) {
        *out = ((high as char).to_digit(16)? * 16 + (low as char).to_digit(16)?) as u8;
    }
    Some(sha)
}

pub fn release() -> Option<Release> {
    let url = option_env!("FURAMI_RIFE_HELPER_URL")?;
    let expected = concat!(
        "https://github.com/Anthodev/furami/releases/download/v",
        env!("CARGO_PKG_VERSION"),
        "/Furami-v",
        env!("CARGO_PKG_VERSION"),
        "-Linux-x64-rife-helper"
    );
    if url != expected {
        return None;
    }
    let bytes = option_env!("FURAMI_RIFE_HELPER_BYTES")?.parse().ok()?;
    if !(1..=MAX_HELPER_BYTES).contains(&bytes) {
        return None;
    }
    let hex = option_env!("FURAMI_RIFE_HELPER_SHA256")?;
    let sha256 = decode_sha(hex)?;
    Some(Release {
        dir: CString::new(format!("4.6-{}", hex.to_ascii_lowercase())).ok()?,
        assets: [
            Asset {
                name: HELPER,
                url,
                bytes,
                sha256,
                mode: 0o700,
            },
            Asset {
                name: MODEL_PARAM,
                url: "https://raw.githubusercontent.com/nihui/rife-ncnn-vulkan/a7532fc3f9f8f008cd6eecd6f2ffe2a9698e0cf7/models/rife-v4.6/flownet.param",
                bytes: 16_532,
                sha256: decode_sha(
                    "724569596bcd1e7b9fa50455c604777ebed99746d2ef40aa86e31b5725f1053c",
                )?,
                mode: 0o600,
            },
            Asset {
                name: MODEL_BIN,
                url: "https://raw.githubusercontent.com/nihui/rife-ncnn-vulkan/a7532fc3f9f8f008cd6eecd6f2ffe2a9698e0cf7/models/rife-v4.6/flownet.bin",
                bytes: 10_614_320,
                sha256: decode_sha(
                    "f334ed2260149ce0188a6dcf049844e8b0cdd912e01cbcfb63553157d2508958",
                )?,
                mode: 0o600,
            },
        ],
    })
}

/// Write the installer’s pinned helper identity without probing the host.
pub fn write_helper_trust(
    mut output: impl Write,
    release: impl Fn() -> Option<Release>,
) -> Result<(), RifeInstallError> {
    #[derive(serde::Serialize)]
    struct HelperTrust<'a> {
        url: &'a str,
        bytes: u64,
        sha256: &'a str,
    }

    let helper = release().ok_or(RifeInstallError::NoRelease)?.assets[0];
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut sha256 = [0; 64];
    for (hex, byte) in sha256.as_chunks_mut::<2>().0.iter_mut().zip(helper.sha256) {
        hex[0] = HEX[usize::from(byte >> 4)];
        hex[1] = HEX[usize::from(byte & 0x0f)];
    }
    let trust = HelperTrust {
        url: helper.url,
        bytes: helper.bytes,
        sha256: std::str::from_utf8(&sha256).expect("ASCII hex"),
    };
    serde_json::to_writer(&mut output, &trust).map_err(io::Error::from)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

/// Whether this build has complete pins and the host downloader exists.
pub fn download_available() -> bool {
    release().is_some()
        && std::fs::metadata(CURL).is_ok_and(|m| {
            m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0 && m.mode() & 0o111 != 0
        })
}

/// Verify and seal a snapshot of the installed files. No network or directory creation.
pub fn load() -> Result<Option<VerifiedRifeInstall>, RifeInstallError> {
    let Some(release) = release() else {
        return Ok(None);
    };
    let Some(cache) = Cache::open(&cache_home()?, false)? else {
        return Ok(None);
    };
    cache.load(&release)
}

/// Download only when explicitly requested. Run on a background worker.
pub fn install() -> Result<VerifiedRifeInstall, RifeInstallError> {
    let release = release().ok_or(RifeInstallError::NoRelease)?;
    let cache = Cache::open(&cache_home()?, true)?.ok_or(RifeInstallError::UnsafeCache)?;
    cache.install(&release, download)
}

fn cache_home() -> Result<PathBuf> {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".cache"))
        })
        .ok_or(RifeInstallError::NoCacheHome)
}

const DIR_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY;

fn open_at(
    dir: libc::c_int,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> io::Result<File> {
    // SAFETY: name is NUL-terminated; a successful open returns an owned fd.
    let fd = unsafe {
        libc::openat(
            dir,
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            mode,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn mkdir_at(dir: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: dir and name remain valid for the syscall.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn fd_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn remove_dir_at(parent: &File, name: &CStr) {
    // SAFETY: name is NUL-terminated; unlinkat does not follow the leaf.
    unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
}

fn create_dir(parent: &File, name: &CStr) -> io::Result<File> {
    mkdir_at(parent, name)?;
    let result = (|| {
        // O_PATH can open a fresh directory even when the umask stripped
        // access. Follow only the kernel's descriptor link to chmod that inode.
        let dir = open_at(
            parent.as_raw_fd(),
            name,
            libc::O_PATH | libc::O_DIRECTORY,
            0,
        )?;
        std::fs::set_permissions(fd_path(&dir), Permissions::from_mode(0o700))?;
        open_at(dir.as_raw_fd(), c".", DIR_FLAGS, 0)
    })();
    if result.is_err() {
        remove_dir_at(parent, name);
    }
    result
}

fn child_dir(parent: &File, name: &CStr, create: bool) -> Result<Option<File>> {
    let open = || open_at(parent.as_raw_fd(), name, DIR_FLAGS, 0);
    let result = match open() {
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            match create_dir(parent, name) {
                Ok(dir) => {
                    if let Err(error) = parent.sync_all() {
                        remove_dir_at(parent, name);
                        return Err(error.into());
                    }
                    Ok(dir)
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => open(),
                Err(error) => return Err(error.into()),
            }
        }
        result => result,
    };
    match result {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            Err(RifeInstallError::UnsafeCache)
        }
        Err(error) => Err(error.into()),
    }
}

fn private_dir(dir: &File, uid: u32) -> Result<()> {
    let meta = dir.metadata()?;
    if meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
        return Err(RifeInstallError::UnsafeCache);
    }
    Ok(())
}

struct Cache {
    dir: File,
    uid: u32,
}

impl Cache {
    fn open(home: &Path, create: bool) -> Result<Option<Self>> {
        if !home.is_absolute() {
            return Err(RifeInstallError::NoCacheHome);
        }
        if home
            .components()
            .any(|component| component == Component::ParentDir)
            || home.as_os_str().as_bytes().contains(&0)
        {
            return Err(RifeInstallError::UnsafeCache);
        }
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let mut dir = open_at(libc::AT_FDCWD, c"/", DIR_FLAGS, 0)?;
        for component in home.components() {
            let name = match component {
                Component::RootDir => continue,
                Component::Normal(name) => {
                    CString::new(name.as_bytes()).map_err(|_| RifeInstallError::UnsafeCache)?
                }
                _ => return Err(RifeInstallError::UnsafeCache),
            };
            let Some(child) = child_dir(&dir, &name, create)? else {
                return Ok(None);
            };
            let meta = child.metadata()?;
            // Root-owned sticky ancestors (e.g. /tmp) may be writable, but
            // another user cannot replace entries owned by us or root there.
            let sticky_root = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
            if (meta.uid() != uid && meta.uid() != 0) || (meta.mode() & 0o022 != 0 && !sticky_root)
            {
                return Err(RifeInstallError::UnsafeCache);
            }
            dir = child;
        }
        if dir.metadata()?.uid() != uid {
            return Err(RifeInstallError::UnsafeCache);
        }
        let Some(dir) = child_dir(&dir, CACHE_DIR, create)? else {
            return Ok(None);
        };
        private_dir(&dir, uid)?;
        Ok(Some(Self { dir, uid }))
    }

    fn load(&self, release: &Release) -> Result<Option<VerifiedRifeInstall>> {
        let Some(dir) = child_dir(&self.dir, &release.dir, false)? else {
            return Ok(None);
        };
        private_dir(&dir, self.uid)?;
        for entry in std::fs::read_dir(fd_path(&dir))? {
            let name = entry?.file_name();
            if !release
                .assets
                .iter()
                .any(|asset| name.as_bytes() == asset.name.to_bytes())
            {
                return Err(RifeInstallError::UnsafeCache);
            }
        }
        let verify = |asset: Asset| {
            let mut file = open_at(
                dir.as_raw_fd(),
                asset.name,
                libc::O_RDONLY | libc::O_NONBLOCK,
                0,
            )
            .map_err(|error| match error.raw_os_error() {
                Some(libc::ENOENT | libc::ELOOP) => RifeInstallError::Integrity(asset.label()),
                _ => error.into(),
            })?;
            let meta = file.metadata()?;
            if !meta.is_file()
                || meta.uid() != self.uid
                || meta.nlink() != 1
                || meta.mode() & 0o7777 != asset.mode
                || meta.len() != asset.bytes
            {
                return Err(RifeInstallError::Integrity(asset.label()));
            }
            VerifiedAsset::from_stream(&mut file, asset)
        };
        let [helper, param, model] = release.assets;
        Ok(Some(VerifiedRifeInstall(Arc::new(VerifiedRifeAssets {
            helper: verify(helper)?,
            param: verify(param)?,
            model: verify(model)?,
        }))))
    }

    fn install(
        &self,
        release: &Release,
        fetch: impl Fn(Asset, &mut File) -> Result<()>,
    ) -> Result<VerifiedRifeInstall> {
        if let Some(install) = self.load(release)? {
            return Ok(install);
        }
        let mut stage = Stage::create(&self.dir)?;
        private_dir(&stage.dir, self.uid)?;
        for asset in release.assets {
            let mut file = open_at(
                stage.dir.as_raw_fd(),
                asset.name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?;
            fetch(asset, &mut file)?;
            // Keep the helper nonexecutable until bytes and transfer are verified.
            file.set_permissions(Permissions::from_mode(asset.mode))?;
            file.sync_all()?;
        }
        stage.dir.sync_all()?;
        // SAFETY: source/destination names are anchored to the same owned cache fd.
        let fd = self.dir.as_raw_fd();
        if unsafe {
            libc::renameat2(
                fd,
                stage.name.as_ptr(),
                fd,
                release.dir.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } == 0
        {
            stage.published = true;
            self.dir.sync_all()?;
        } else {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
        // In particular, never accept a concurrent winner by mere existence.
        self.load(release)?.ok_or(RifeInstallError::UnsafeCache)
    }
}

struct Stage<'a> {
    parent: &'a File,
    dir: File,
    name: CString,
    published: bool,
}

impl<'a> Stage<'a> {
    fn create(parent: &'a File) -> Result<Self> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        loop {
            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
            let name = CString::new(format!(".stage-{}-{serial}", std::process::id()))
                .expect("ASCII stage name");
            match create_dir(parent, &name) {
                Ok(dir) => {
                    return Ok(Self {
                        parent,
                        dir,
                        name,
                        published: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if !self.published {
            // SAFETY: remove only our fixed leaf names relative to the stage fd,
            // never follow links or recursively delete an unfamiliar tree.
            unsafe {
                for name in [HELPER, MODEL_BIN, MODEL_PARAM] {
                    libc::unlinkat(self.dir.as_raw_fd(), name.as_ptr(), 0);
                }
            }
            remove_dir_at(self.parent, &self.name);
        }
    }
}

impl VerifiedAsset {
    fn from_stream(input: &mut impl Read, asset: Asset) -> Result<Self> {
        let executable = asset.mode & 0o111 != 0;
        let (mut file, exec_sealing) = create_memfd(asset.name, executable)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        verify_stream(input, &mut file, asset)?;
        if executable {
            file.set_permissions(Permissions::from_mode(asset.mode))?;
        }
        let seals = CONTENT_SEALS | if exec_sealing { libc::F_SEAL_EXEC } else { 0 };
        // SAFETY: this is an owned, sealable memfd with no writable mappings.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
            return Err(io::Error::last_os_error().into());
        }

        // Reopen only this sealed inode. The helper must have no writable
        // open file description left when Linux executes it.
        let read_only = File::open(fd_path(&file))?;
        Ok(Self {
            file: read_only,
            identity: (asset.bytes, asset.sha256),
        })
    }
}

fn create_memfd(name: &CStr, executable: bool) -> io::Result<(File, bool)> {
    let base = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    let exec_flag = if executable {
        libc::MFD_EXEC
    } else {
        libc::MFD_NOEXEC_SEAL
    };
    let create = |flags| {
        // SAFETY: name is NUL-terminated; success returns a new owned fd.
        let fd = unsafe { libc::memfd_create(name.as_ptr(), flags) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    };
    match create(base | exec_flag) {
        Ok(file) => Ok((file, true)),
        // Kernels predating the exec flags also lack F_SEAL_EXEC.
        Err(error) if error.raw_os_error() == Some(libc::EINVAL) => Ok((create(base)?, false)),
        Err(error) => Err(error),
    }
}

fn verify_stream(input: &mut impl Read, output: &mut impl Write, asset: Asset) -> Result<()> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    let mut remaining = asset.bytes;
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let n = input.read(&mut buffer[..limit])?;
        if n == 0 {
            return Err(RifeInstallError::Integrity(asset.label()));
        }
        hasher.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
        remaining -= n as u64;
    }
    if input.read(&mut buffer[..1])? != 0 || hasher.finalize()[..] != asset.sha256 {
        return Err(RifeInstallError::Integrity(asset.label()));
    }
    Ok(())
}

fn download(asset: Asset, file: &mut File) -> Result<()> {
    if let Some(target) = transfer(asset.url, asset, file, asset.name == HELPER)? {
        transfer(target.as_str(), asset, file, false)?;
    }
    Ok(())
}

fn transfer(url: &str, asset: Asset, file: &mut File, can_redirect: bool) -> Result<Option<Url>> {
    let mut child = Command::new(CURL)
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--globoff",
            "--include",
            "--proto",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "120",
            "--max-filesize",
        ])
        .arg(asset.bytes.to_string())
        .args(["--url", url])
        // Do not give host curl AppImage's libraries, proxy settings, custom CA
        // configuration, or other user environment overrides.
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().expect("piped curl stdout"));
    let result = response(&mut stdout, asset, file, can_redirect);
    drop(stdout);
    if !matches!(&result, Ok(None)) {
        // Redirect responses are not downloaded; they supply only a validated
        // Location. A rejected or oversized response is also stopped early.
        let _ = child.kill();
    }
    let status = child.wait()?;
    let target = result?;
    if target.is_none() && !status.success() {
        return Err(RifeInstallError::Download(asset.label()));
    }
    Ok(target)
}

fn response(
    input: &mut impl BufRead,
    asset: Asset,
    file: &mut File,
    can_redirect: bool,
) -> Result<Option<Url>> {
    let failed = || RifeInstallError::Download(asset.label());
    let mut headers = (&mut *input).take(16 * 1024);
    let mut line = Vec::new();
    headers.read_until(b'\n', &mut line)?;
    let status = line.strip_suffix(b"\r\n").ok_or_else(failed)?;
    let mut fields = status.split(|byte| *byte == b' ');
    if !fields
        .next()
        .is_some_and(|field| field.starts_with(b"HTTP/"))
    {
        return Err(failed());
    }
    let redirect = match fields.next() {
        Some(b"200") => false,
        Some(b"301" | b"302" | b"303" | b"307" | b"308") if can_redirect => true,
        _ => return Err(failed()),
    };
    let mut target = None;
    loop {
        line.clear();
        headers.read_until(b'\n', &mut line)?;
        let header = line.strip_suffix(b"\r\n").ok_or_else(failed)?;
        if header.is_empty() {
            break;
        }
        if redirect
            && let Some(colon) = header.iter().position(|byte| *byte == b':')
            && header[..colon].eq_ignore_ascii_case(b"location")
        {
            if target.is_some() {
                return Err(failed());
            }
            let value = std::str::from_utf8(&header[colon + 1..])
                .map_err(|_| failed())?
                .trim();
            target = Some(allowed_redirect(value).ok_or_else(failed)?);
        }
    }
    if redirect {
        return target.map(Some).ok_or_else(failed);
    }
    verify_stream(input, file, asset)?;
    Ok(None)
}

fn allowed_redirect(value: &str) -> Option<Url> {
    let authority = value
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    // Check the literal authority as well as parsed fields. Do not normalize
    // credentials, escaped hosts or parser-specific backslash equivalents.
    if !matches!(
        authority,
        "release-assets.githubusercontent.com"
            | "release-assets.githubusercontent.com:443"
            | "objects.githubusercontent.com"
            | "objects.githubusercontent.com:443"
    ) || value
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte == b'\\')
    {
        return None;
    }
    let url = Url::parse(value).ok()?;
    (url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && url.fragment().is_none())
    .then_some(url)
}

#[cfg(test)]
pub(crate) fn fixture_install() -> VerifiedRifeInstall {
    let make = |name, mode| {
        let bytes = b"abc";
        let asset = Asset {
            name,
            url: "",
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
            mode,
        };
        VerifiedAsset::from_stream(&mut bytes.as_slice(), asset).unwrap()
    };
    VerifiedRifeInstall(Arc::new(VerifiedRifeAssets {
        helper: make(HELPER, 0o700),
        param: make(MODEL_PARAM, 0o600),
        model: make(MODEL_BIN, 0o600),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rife_install_write_helper_trust_publishes_exact_pinned_record() {
        let mut pinned = pinned_fixture();

        pinned.assets[0].url = "https://example.test/Furami-v2.2.1-Linux-x64-rife-helper";
        let sha = pinned.assets[0]
            .sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let expected = format!(
            "{{\"url\":\"https://example.test/Furami-v2.2.1-Linux-x64-rife-helper\",\"bytes\":3,\"sha256\":\"{sha}\"}}\n"
        );
        let mut trusted = Vec::new();
        write_helper_trust(&mut trusted, || {
            let mut release = pinned_fixture();
            release.assets[0].url = "https://example.test/Furami-v2.2.1-Linux-x64-rife-helper";
            Some(release)
        })
        .unwrap();
        assert_eq!(trusted, expected.as_bytes());
        assert!(matches!(
            write_helper_trust(&mut Vec::new(), || None),
            Err(RifeInstallError::NoRelease),
        ));
    }

    use std::fs::{self, DirBuilder};
    use std::os::unix::fs::{DirBuilderExt, FileExt};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            loop {
                let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
                let path = PathBuf::from(format!(
                    "/tmp/furami-rife-test-{}-{serial}",
                    std::process::id()
                ));
                match DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(error) => panic!("temporary cache: {error}"),
                }
            }
        }

        fn cache_path(&self) -> PathBuf {
            self.0.join("furami-rife")
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn pinned_fixture() -> Release {
        Release {
            dir: CString::new("fixture").unwrap(),
            assets: [HELPER, MODEL_PARAM, MODEL_BIN].map(|name| Asset {
                name,
                url: "",
                bytes: 3,
                sha256: decode_sha(
                    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                )
                .unwrap(),
                mode: if name == HELPER { 0o700 } else { 0o600 },
            }),
        }
    }

    #[test]
    fn rife_install_never_publishes_corrupt_or_overlong_transfer() {
        let temp = Temp::new();
        let cache = Cache::open(&temp.0, true).unwrap().unwrap();
        let release = pinned_fixture();
        for bad in [b"abd".as_slice(), b"abcd".as_slice()] {
            let result = cache.install(&release, |asset, file| {
                let mut input = if asset.name == MODEL_PARAM {
                    bad
                } else {
                    b"abc"
                };
                verify_stream(&mut input, file, asset)
            });
            assert!(matches!(
                result,
                Err(RifeInstallError::Integrity("flownet.param"))
            ));
            assert_eq!(cache.load(&release).unwrap(), None);
            assert!(fs::read_dir(temp.cache_path()).unwrap().next().is_none());
        }
    }

    #[test]
    fn rife_install_rejects_extra_model_directory_entries() {
        let temp = Temp::new();
        let cache = Cache::open(&temp.0, true).unwrap().unwrap();
        let release = pinned_fixture();
        cache
            .install(&release, |asset, file| {
                verify_stream(&mut b"abc".as_slice(), file, asset)
            })
            .unwrap();
        fs::write(temp.cache_path().join("fixture/untracked"), b"").unwrap();
        assert!(matches!(
            cache.load(&release),
            Err(RifeInstallError::UnsafeCache)
        ));
    }

    #[test]
    fn rife_install_validates_redirect_before_contacting_the_cdn() {
        let temp = Temp::new();
        let mut file = File::create(temp.0.join("download")).unwrap();
        let asset = pinned_fixture().assets[0];
        let github = b"HTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com/object?token=redacted\r\n\r\n";
        let target = response(&mut github.as_slice(), asset, &mut file, true)
            .unwrap()
            .unwrap();
        assert_eq!(
            target.host_str(),
            Some("release-assets.githubusercontent.com")
        );
        assert!(response(&mut github.as_slice(), asset, &mut file, false).is_err());
        for target in [
            "https://objects.githubusercontent.com.evil.example/object",
            "https://objects.githubusercontent.com:8443/object",
            "https://identity@objects.githubusercontent.com/object",
            "http://objects.githubusercontent.com/object",
        ] {
            let headers = format!("HTTP/2 302\r\nLocation: {target}\r\n\r\n");
            assert!(response(&mut headers.as_bytes(), asset, &mut file, true).is_err());
        }
    }

    #[test]
    fn rife_install_rejects_an_invalid_concurrent_winner() {
        let temp = Temp::new();
        let cache = Cache::open(&temp.0, true).unwrap().unwrap();
        let release = pinned_fixture();
        let winner = temp.cache_path().join("fixture");
        let result = cache.install(&release, |asset, file| {
            if asset.name == MODEL_PARAM {
                DirBuilder::new().mode(0o700).create(&winner).unwrap();
                // A symlink pointing to correctly hashed bytes is not an installation.
                let source = temp.0.join("external");
                fs::write(&source, b"abc").unwrap();
                std::os::unix::fs::symlink(source, winner.join("furami-rife-helper")).unwrap();
            }
            verify_stream(&mut b"abc".as_slice(), file, asset)
        });
        assert!(matches!(
            result,
            Err(RifeInstallError::Integrity("furami-rife-helper"))
        ));
        assert!(
            fs::symlink_metadata(winner.join("furami-rife-helper"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(fs::read_dir(temp.cache_path()).unwrap().count(), 1);
    }

    #[test]
    fn rife_install_rechecks_corrupt_cache_and_refuses_to_replace_it() {
        let temp = Temp::new();
        let cache = Cache::open(&temp.0, true).unwrap().unwrap();
        let release = pinned_fixture();
        let verified = cache
            .install(&release, |asset, file| {
                verify_stream(&mut b"abc".as_slice(), file, asset)
            })
            .unwrap();
        assert_eq!(cache.load(&release).unwrap(), Some(verified.clone()));
        let model = temp.cache_path().join("fixture/flownet.bin");
        fs::write(&model, b"abd").unwrap();
        assert!(matches!(
            cache.load(&release),
            Err(RifeInstallError::Integrity("flownet.bin"))
        ));
        assert!(matches!(
            cache.install(&release, |_, _| panic!(
                "corrupt cache must not trigger download"
            )),
            Err(RifeInstallError::Integrity("flownet.bin"))
        ));
        assert_eq!(fs::read(model).unwrap(), b"abd");
    }

    #[test]
    fn rife_install_retains_sealed_bytes_after_cache_replacement_and_overwrite() {
        let temp = Temp::new();
        let cache = Cache::open(&temp.0, true).unwrap().unwrap();
        let mut release = pinned_fixture();
        let contents = [b"abc", b"def", b"ghi"];
        for (asset, bytes) in release.assets.iter_mut().zip(contents) {
            asset.sha256 = Sha256::digest(bytes).into();
        }
        let install = cache
            .install(&release, |asset, file| {
                let index = release
                    .assets
                    .iter()
                    .position(|pin| pin.name == asset.name)
                    .unwrap();
                verify_stream(&mut contents[index].as_slice(), file, asset)
            })
            .unwrap();
        let retained = install.clone();
        let fds = install.raw_fds();
        drop(install);

        let cache_dir = temp.cache_path().join("fixture");
        let replacement = temp.0.join("replacement");
        fs::write(&replacement, b"BAD").unwrap();
        fs::set_permissions(&replacement, Permissions::from_mode(0o700)).unwrap();
        fs::rename(replacement, cache_dir.join("furami-rife-helper")).unwrap();
        fs::write(cache_dir.join("flownet.param"), b"BAD").unwrap();
        fs::remove_file(cache_dir.join("flownet.bin")).unwrap();
        assert!(matches!(
            cache.load(&release),
            Err(RifeInstallError::Integrity("furami-rife-helper"))
        ));

        assert_eq!(retained.raw_fds(), fds);
        for ((fd, asset), expected) in fds.into_iter().zip(release.assets).zip(contents) {
            let proc_fd = PathBuf::from(format!("/proc/self/fd/{fd}"));
            assert_eq!(fs::read(&proc_fd).unwrap(), expected.as_slice());
            assert_eq!(fs::metadata(&proc_fd).unwrap().mode() & 0o7777, asset.mode);

            // SAFETY: retained owns fd and these fcntl queries do not alter it.
            unsafe {
                assert_eq!(libc::fcntl(fd, libc::F_GETFD), libc::FD_CLOEXEC);
                assert_eq!(
                    libc::fcntl(fd, libc::F_GETFL) & libc::O_ACCMODE,
                    libc::O_RDONLY
                );
            }
            let writable = fs::OpenOptions::new().write(true).open(proc_fd).unwrap();
            for attempt in [
                writable.write_at(b"X", 0).map(|_| ()),
                writable.set_len(asset.bytes - 1),
                writable.set_len(asset.bytes + 1),
            ] {
                assert_eq!(attempt.unwrap_err().raw_os_error(), Some(libc::EPERM));
            }
            // SAFETY: this descriptor is live and the seals argument is an int.
            let added =
                unsafe { libc::fcntl(writable.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_GROW) };
            assert_eq!(added, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        }
    }
}
