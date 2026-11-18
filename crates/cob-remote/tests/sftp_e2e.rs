//! End-to-end SFTP test against an in-process russh server backed by a tempdir.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cob_remote::RemoteFs;
use cob_ssh::{SshAuth, SshConfig, connect_session};
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::rand_core::UnwrapErr;
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, ChannelOpenHandle, Handler as ServerHandler, Msg, Server as _};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File as SftpFile, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode,
    Version,
};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const REMOTE_ROOT: &str = "/ws";

struct TestServer {
    root: PathBuf,
}

impl russh::server::Server for TestServer {
    type Handler = TestSession;

    fn new_client(&mut self, _peer: Option<SocketAddr>) -> Self::Handler {
        TestSession {
            root: self.root.clone(),
            channels: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

struct TestSession {
    root: PathBuf,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl ServerHandler for TestSession {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let Some(channel) = self.channels.lock().await.remove(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel.id())?;
        let handler = TempFs::new(self.root.clone());
        tokio::spawn(async move {
            russh_sftp::server::run(channel.into_stream(), handler).await;
        });
        Ok(())
    }
}

enum OpenHandle {
    File(File),
    Dir {
        entries: Vec<(String, FileAttributes)>,
        read: bool,
    },
}

struct TempFs {
    root: PathBuf,
    handles: HashMap<String, OpenHandle>,
    next: u64,
}

impl TempFs {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            handles: HashMap::new(),
            next: 1,
        }
    }

    fn local(&self, path: &str) -> PathBuf {
        let relative = path.strip_prefix(REMOTE_ROOT).unwrap_or(path);
        self.root.join(relative.trim_start_matches('/'))
    }

    fn next_handle(&mut self, handle: OpenHandle) -> String {
        let id = format!("h{}", self.next);
        self.next += 1;
        self.handles.insert(id.clone(), handle);
        id
    }

    fn status(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_string(),
            language_tag: "en-US".to_string(),
        }
    }

    fn error(id: u32, code: StatusCode) -> Status {
        Status {
            id,
            status_code: code,
            error_message: code.to_string(),
            language_tag: "en-US".to_string(),
        }
    }
}

impl russh_sftp::server::Handler for TempFs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let remote = if path.starts_with(REMOTE_ROOT) {
            path
        } else if path == "/" || path.is_empty() {
            REMOTE_ROOT.to_string()
        } else {
            format!("{REMOTE_ROOT}/{}", path.trim_start_matches('/'))
        };
        if !self.local(&remote).exists() {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Name {
            id,
            files: vec![SftpFile::new(remote, FileAttributes::dummy())],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let metadata = fs::metadata(self.local(&path)).map_err(|_| StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let metadata =
            fs::symlink_metadata(self.local(&path)).map_err(|_| StatusCode::NoSuchFile)?;
        let name = Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        Ok(Attrs {
            id,
            attrs: file_attributes(&name, &metadata),
        })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let file = OpenOptions::from(pflags)
            .open(self.local(&filename))
            .map_err(|_| StatusCode::Failure)?;
        Ok(Handle {
            id,
            handle: self.next_handle(OpenHandle::File(file)),
        })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let Some(OpenHandle::File(file)) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        let mut buffer = vec![0u8; len as usize];
        let read = file.read(&mut buffer).map_err(|_| StatusCode::Failure)?;
        if read == 0 {
            return Err(StatusCode::Eof);
        }
        buffer.truncate(read);
        Ok(Data { id, data: buffer })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let Some(OpenHandle::File(file)) = self.handles.get_mut(&handle) else {
            return Ok(Self::error(id, StatusCode::Failure));
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        file.write_all(&data).map_err(|_| StatusCode::Failure)?;
        Ok(Self::status(id))
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(Self::status(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let local = self.local(&path);
        let mut entries = Vec::new();
        for entry in fs::read_dir(&local).map_err(|_| StatusCode::NoSuchFile)? {
            let entry = entry.map_err(|_| StatusCode::Failure)?;
            let name = entry.file_name().to_string_lossy().to_string();
            let metadata = entry.metadata().map_err(|_| StatusCode::Failure)?;
            // A name with this fixture suffix is reported without any long
            // attributes, like servers that answer `READDIR` with bare names.
            // The client must fall back to `LSTAT` for it.
            let attrs = if name.ends_with(".noattrs") {
                FileAttributes::default()
            } else {
                file_attributes(&name, &metadata)
            };
            entries.push((name, attrs));
        }
        Ok(Handle {
            id,
            handle: self.next_handle(OpenHandle::Dir {
                entries,
                read: false,
            }),
        })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let Some(OpenHandle::Dir { entries, read }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        if *read {
            return Err(StatusCode::Eof);
        }
        *read = true;
        Ok(Name {
            id,
            files: entries
                .drain(..)
                .map(|(name, attrs)| SftpFile::new(name, attrs))
                .collect(),
        })
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        fs::remove_file(self.local(&filename)).map_err(|_| StatusCode::Failure)?;
        Ok(Self::status(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        fs::create_dir(self.local(&path)).map_err(|_| StatusCode::Failure)?;
        Ok(Self::status(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        fs::remove_dir(self.local(&path)).map_err(|_| StatusCode::Failure)?;
        Ok(Self::status(id))
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, Self::Error> {
        fs::rename(self.local(&oldpath), self.local(&newpath)).map_err(|_| StatusCode::Failure)?;
        Ok(Self::status(id))
    }
}

/// A name the server reports as a symbolic link without needing the
/// privilege to create one. Most Windows accounts cannot call
/// `CreateSymbolicLink`; without this fixture the client's "refuse a link as
/// a copy source" and "skip links inside a copied directory" rules would
/// never run on such a host.
fn is_link_fixture(name: &str) -> bool {
    name.ends_with(".link")
}

/// SFTP attributes for the file the `lstat`/`readdir` path saw.
///
/// `FileAttributes::from` maps a metadata entry to a regular file or a
/// directory only; a symlink has to be marked explicitly or the client would
/// follow it.
fn file_attributes(name: &str, metadata: &std::fs::Metadata) -> FileAttributes {
    let mut attrs = FileAttributes::from(metadata);
    if metadata.file_type().is_symlink() || is_link_fixture(name) {
        attrs.set_regular(false);
        attrs.set_symlink(true);
    }
    attrs
}

/// Create a file symlink, or report that the host refuses symlinks.
fn symlink_file(source: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(source, link).is_ok()
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(source, link).is_ok()
    }
}

fn temp_root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("hello.txt"), "hello remote\n").unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    // An empty directory must not advertise an expand arrow.
    fs::create_dir(dir.path().join("empty")).unwrap();
    // The server reports this one with no long attributes at all.
    fs::write(dir.path().join("mystery.noattrs"), "mystery bytes\n").unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sftp_list_read_write_rename_delete() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = temp_root();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    let mut server = TestServer {
        root: root.path().to_path_buf(),
    };
    tokio::spawn(async move {
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();

    let session = connect_session(SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
    })
    .await
    .expect("ssh connect");

    let fs = RemoteFs::connect(session.control.clone(), REMOTE_ROOT)
        .await
        .expect("sftp connect");
    let listing = fs.list("", false, false).await.expect("list");
    let entry = |name: &str| {
        listing
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("{name} missing from listing"))
    };
    assert_eq!(entry("hello.txt").kind, cob_remote::RemoteKind::File);
    assert_eq!(entry("src").kind, cob_remote::RemoteKind::Dir);
    // A non-empty directory may be expanded; an empty one may not.
    assert!(entry("src").has_children);
    assert!(!entry("empty").has_children);

    // The server omitted the long attributes for this entry. Without a
    // fallback it would appear as a 0-byte `Other`; LSTAT recovers the file
    // type and size.
    let mystery = entry("mystery.noattrs");
    assert_eq!(mystery.kind, cob_remote::RemoteKind::File);
    assert_eq!(mystery.size, Some("mystery bytes\n".len() as u64));

    // Settings excludes filter the FILES listing only.
    fs.write_file("debug.log", b"ignored\n").await.unwrap();
    let mut filtered_fs = fs.clone();
    filtered_fs.set_excludes(vec!["*.log".to_string()]);
    let filtered = filtered_fs
        .list("", false, false)
        .await
        .expect("filtered list");
    assert!(
        !filtered
            .entries
            .iter()
            .any(|entry| entry.name == "debug.log"),
        "set_excludes must filter the listing"
    );
    assert!(
        fs.list_all("")
            .await
            .expect("unfiltered")
            .iter()
            .any(|entry| entry.name == "debug.log"),
        "transfers must still see excluded entries"
    );
    fs.delete_file("debug.log").await.unwrap();

    // `.gitignore` hides entries unless the caller asks to show them, and
    // showing them skips fetching the ignore files entirely.
    fs.write_file(".gitignore", b"*.secret\n").await.unwrap();
    fs.write_file("hidden.secret", b"secret\n").await.unwrap();
    let gitignored = fs.list("", true, false).await.expect("gitignored listing");
    assert!(
        !gitignored
            .entries
            .iter()
            .any(|entry| entry.name == "hidden.secret"),
        "a `.gitignore` match must not be listed"
    );
    let shown = fs.list("", true, true).await.expect("show ignored listing");
    assert!(
        shown
            .entries
            .iter()
            .any(|entry| entry.name == "hidden.secret"),
        "show_ignored must keep a `.gitignore` match"
    );
    fs.delete_file("hidden.secret").await.unwrap();
    fs.delete_file(".gitignore").await.unwrap();

    // Listing a file is refused; only directories are listed.
    assert!(matches!(
        fs.list("hello.txt", false, false).await,
        Err(cob_remote::RemoteFsError::BadPath(_))
    ));
    // The relative path is normalized before it reaches the server.
    let nested = fs
        .list("./src//", false, false)
        .await
        .expect("normalized listing");
    assert_eq!(nested.path, "src");
    assert_eq!(nested.abs_path, format!("{REMOTE_ROOT}/src"));
    assert_eq!(nested.entries.len(), 1);

    // The workspace picker lists directories only, sorted, and rejects a
    // relative path before opening any SFTP channel.
    let dirs = cob_remote::list_remote_dirs(&session.control, REMOTE_ROOT)
        .await
        .expect("picker listing");
    assert_eq!(
        dirs,
        vec![
            cob_remote::RemoteDirEntry {
                name: "empty".to_string(),
                path: format!("{REMOTE_ROOT}/empty"),
            },
            cob_remote::RemoteDirEntry {
                name: "src".to_string(),
                path: format!("{REMOTE_ROOT}/src"),
            },
        ]
    );
    assert!(
        cob_remote::list_remote_dirs(&session.control, "relative/path")
            .await
            .is_err()
    );
    assert_eq!(
        cob_remote::canonical_remote_dir(&session.control, REMOTE_ROOT)
            .await
            .expect("canonical dir"),
        REMOTE_ROOT
    );

    let file = fs.read_file("hello.txt").await.expect("read");
    assert_eq!(file.text, "hello remote\n");

    fs.write_file("new.txt", b"new content\n")
        .await
        .expect("write");
    let written = fs.read_file("new.txt").await.expect("read new");
    assert_eq!(written.text, "new content\n");

    fs.create_dir("docs").await.expect("mkdir");
    fs.rename("new.txt", "docs/new.txt").await.expect("rename");
    assert!(fs.read_file("docs/new.txt").await.is_ok());

    fs.delete_file("docs/new.txt").await.expect("delete file");
    fs.delete_dir("docs").await.expect("delete dir");
    assert!(fs.list("docs", false, false).await.is_err());

    // A directory cannot be copied inside itself; nothing may be created.
    assert!(matches!(
        fs.copy("src", "src/inner").await,
        Err(cob_remote::RemoteFsError::BadPath(_))
    ));
    assert!(fs.list("src/inner", false, false).await.is_err());

    // Directory copy recurses on the remote side; recursive delete removes
    // the whole tree, including a non-empty directory.
    fs.copy("src", "src copy").await.expect("copy dir");
    assert_eq!(
        fs.read_file("src copy/main.rs")
            .await
            .expect("read copied")
            .text,
        "fn main() {}\n"
    );
    fs.delete("src copy", true).await.expect("recursive delete");
    assert!(fs.list("src copy", false, false).await.is_err());

    // The server reports `*.link` entries as symlinks. A link inside a copied
    // directory is skipped rather than followed, and a link cannot be a copy
    // source: both guards run on every host, not only where the account may
    // create real symlinks.
    fs::write(root.path().join("src/inner.link"), "target\n").unwrap();
    fs.copy("src", "src-link-fixture")
        .await
        .expect("copy dir with a reported link");
    assert!(fs.read_file("src-link-fixture/main.rs").await.is_ok());
    assert!(fs.stat("src-link-fixture/inner.link").await.is_err());
    assert!(matches!(
        fs.copy("src/inner.link", "copied-link").await,
        Err(cob_remote::RemoteFsError::Sftp(_))
    ));
    fs.delete("src-link-fixture", true)
        .await
        .expect("remove fixture copy");
    fs.delete_file("src/inner.link")
        .await
        .expect("remove fixture link");

    // Encoding and line endings survive a remote round trip.
    fs.write_file_encoded(
        "bom.txt",
        "a\nb\n",
        cob_fs::TextEncoding::Utf8Bom,
        cob_fs::LineEnding::Crlf,
        None,
        false,
    )
    .await
    .expect("write encoded");
    let bom = fs.read_file("bom.txt").await.expect("read encoded");
    assert_eq!(bom.encoding, cob_fs::TextEncoding::Utf8Bom);
    assert_eq!(bom.eol, cob_fs::LineEnding::Crlf);

    // A stale etag cannot overwrite the remote file.
    let stale = fs
        .write_file_encoded(
            "bom.txt",
            "stale\n",
            cob_fs::TextEncoding::Utf8Bom,
            cob_fs::LineEnding::Lf,
            Some("wrong-etag"),
            false,
        )
        .await;
    assert!(matches!(
        stale,
        Err(cob_remote::RemoteFsError::Conflict { .. })
    ));

    // A change that keeps the byte count (and usually lands in the same
    // second) must still be detected: the etag hashes the content.
    let before = fs.read_file("hello.txt").await.expect("read before");
    fs.write_file("hello.txt", b"hello remoteX\n")
        .await
        .expect("same-length write");
    let same_length = fs
        .write_file_encoded(
            "hello.txt",
            "other\n",
            cob_fs::TextEncoding::Utf8,
            cob_fs::LineEnding::Lf,
            Some(&before.etag),
            false,
        )
        .await;
    assert!(
        matches!(same_length, Err(cob_remote::RemoteFsError::Conflict { .. })),
        "a same-length edit was not detected: {same_length:?}"
    );

    // Force ignores the stale etag and replaces the file.
    fs.write_file_encoded(
        "bom.txt",
        "forced\n",
        cob_fs::TextEncoding::Utf8Bom,
        cob_fs::LineEnding::Lf,
        Some("wrong-etag"),
        true,
    )
    .await
    .expect("forced write");
    assert_eq!(fs.read_file("bom.txt").await.unwrap().text, "forced\n");

    // A save with the current etag replaces the content and keeps the file.
    let etag = fs.read_file("bom.txt").await.unwrap().etag;
    fs.write_file_encoded(
        "bom.txt",
        "second\n",
        cob_fs::TextEncoding::Utf8Bom,
        cob_fs::LineEnding::Lf,
        Some(&etag),
        false,
    )
    .await
    .expect("save with etag");
    assert_eq!(fs.read_file("bom.txt").await.unwrap().text, "second\n");

    // Streaming transfers report progress, keep the target atomic, and clean
    // up their partial temp file when cancelled.
    let staging = tempfile::tempdir().unwrap();
    let source = staging.path().join("streamed.txt");
    let payload = "streamed line\n".repeat(2_000);
    fs::write(&source, &payload).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut uploaded = 0u64;
    fs.upload_stream(&source, "streamed.txt", &cancel, &mut |done| {
        uploaded = done
    })
    .await
    .expect("stream upload");
    assert_eq!(uploaded, payload.len() as u64);
    assert_eq!(
        fs.read_file("streamed.txt")
            .await
            .expect("read upload")
            .text,
        payload
    );

    // A second upload replaces the target atomically.
    let replacement = "replacement\n";
    fs::write(&source, replacement).unwrap();
    fs.upload_stream(&source, "streamed.txt", &cancel, &mut |_| {})
        .await
        .expect("replace by stream");
    assert_eq!(
        fs.read_file("streamed.txt")
            .await
            .expect("read replaced")
            .text,
        replacement
    );
    fs::write(&source, &payload).unwrap();
    fs.upload_stream(&source, "streamed.txt", &cancel, &mut |_| {})
        .await
        .expect("restore payload");

    let downloaded = staging.path().join("downloaded.txt");
    let mut reported = 0u64;
    fs.download_stream("streamed.txt", &downloaded, &cancel, &mut |done| {
        reported = done
    })
    .await
    .expect("stream download");
    assert_eq!(reported, payload.len() as u64);
    assert_eq!(fs::read_to_string(&downloaded).unwrap(), payload);

    let cancelled = std::sync::atomic::AtomicBool::new(true);
    assert!(matches!(
        fs.upload_stream(&source, "streamed.txt", &cancelled, &mut |_| {})
            .await,
        Err(cob_remote::RemoteFsError::Cancelled)
    ));
    assert_eq!(
        fs.read_file("streamed.txt")
            .await
            .expect("target kept")
            .text,
        payload
    );
    // A name that already exists locally is refused and left untouched.
    let existing = staging.path().join("existing.txt");
    fs::write(&existing, "keep me\n").unwrap();
    assert!(matches!(
        fs.download_stream("streamed.txt", &existing, &cancel, &mut |_| {})
            .await,
        Err(cob_remote::RemoteFsError::Exists(_))
    ));
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep me\n");

    let cancelled_download = staging.path().join("cancelled.txt");
    assert!(matches!(
        fs.download_stream("streamed.txt", &cancelled_download, &cancelled, &mut |_| {})
            .await,
        Err(cob_remote::RemoteFsError::Cancelled)
    ));
    assert!(
        !cancelled_download.exists(),
        "a cancelled download must not leave a partial local file"
    );

    // `list_all` is the transfer listing: unlike the FILES listing it keeps
    // dotfiles and dependency directories, so moving a directory is lossless.
    fs.write_file(".hidden.txt", b"hidden\n").await.unwrap();
    let all = fs.list_all("").await.expect("unfiltered listing");
    assert!(all.iter().any(|entry| entry.name == ".hidden.txt"));
    let filtered = fs.list("", false, false).await.expect("filtered listing");
    assert!(
        !filtered
            .entries
            .iter()
            .any(|entry| entry.name == ".hidden.txt")
    );
    fs.delete_file(".hidden.txt").await.unwrap();

    // Mutations never follow a symlink: deleting or moving the link leaves the
    // target alone, and copying a link is refused.
    if symlink_file(
        &root.path().join("hello.txt"),
        &root.path().join("link.txt"),
    ) {
        // Earlier steps rewrote hello.txt; compare against its current
        // content so this checks only that deleting the link leaves the
        // target untouched.
        let target_before = fs::read_to_string(root.path().join("hello.txt")).unwrap();
        fs.delete_file("link.txt").await.expect("delete link");
        assert!(fs::symlink_metadata(root.path().join("link.txt")).is_err());
        assert_eq!(
            fs::read_to_string(root.path().join("hello.txt")).unwrap(),
            target_before
        );

        assert!(symlink_file(
            &root.path().join("hello.txt"),
            &root.path().join("link.txt")
        ));
        fs.rename("link.txt", "moved.txt")
            .await
            .expect("rename link");
        assert!(
            fs::symlink_metadata(root.path().join("moved.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::symlink_metadata(root.path().join("hello.txt"))
                .unwrap()
                .file_type()
                .is_file(),
            true
        );

        assert!(fs.copy("moved.txt", "copied.txt").await.is_err());
        assert!(fs::symlink_metadata(root.path().join("copied.txt")).is_err());

        // A link inside a copied directory is skipped rather than followed:
        // copying it would import content from outside the workspace.
        assert!(symlink_file(
            &root.path().join("hello.txt"),
            &root.path().join("src/link-inside.txt")
        ));
        fs.copy("src", "src-with-link")
            .await
            .expect("copy dir with link");
        assert!(fs.read_file("src-with-link/main.rs").await.is_ok());
        assert!(fs.stat("src-with-link/link-inside.txt").await.is_err());
        fs.delete("src-with-link", true).await.expect("cleanup");
        fs.delete_file("src/link-inside.txt")
            .await
            .expect("remove link");

        // A dangling symlink must not redirect a newly created file outside
        // the workspace: O_EXCL refuses the link itself.
        let outside = root
            .path()
            .parent()
            .unwrap()
            .join(format!("cobdeck-outside-{}.txt", std::process::id()));
        let _ = fs::remove_file(&outside);
        if symlink_file(&outside, &root.path().join("dangling.txt")) {
            assert!(fs.create_file("dangling.txt").await.is_err());
            assert!(
                !outside.exists(),
                "create_file followed a dangling symlink outside the workspace"
            );
            // A copy writes the same way and must not follow the link either.
            assert!(fs.copy("hello.txt", "dangling.txt").await.is_err());
            assert!(
                !outside.exists(),
                "copy followed a dangling symlink outside the workspace"
            );
        }
    }

    // The cached subsystem is released on shutdown, and no new channel can be
    // opened on a closed connection (the cache used to hand out a dead one).
    session.control.shutdown().await;
    assert!(
        session.control.sftp().await.is_err(),
        "a closed connection must not serve the cached SFTP session"
    );

    let _ = Path::new("");
    let _ = session.terminal;
}
