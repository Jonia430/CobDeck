//! Process ownership is independent of window connections. Dropping the
//! owner closes the child's private stdin. Never signal a process by PID.
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use cob_server_protocol::{CAPABILITY_LOCAL, CAPABILITY_TREE, LocalEndpoint};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};

use crate::{Client, ClientError, ClientIdentity, DEFAULT_HANDSHAKE_TIMEOUT, protocol_violation};

pub struct LocalServer {
    child: Child,
    address: LocalEndpoint,
}

impl LocalServer {
    /// Launch exactly one child. The caller selects a verified image, working
    /// directory and diagnostic log. No endpoint is read from a state file.
    pub async fn launch(command: &mut Command, desktop: &Path) -> Result<Self, ClientError> {
        command
            .arg("--local")
            .arg("--state-dir")
            .arg(desktop)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(false);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing startup pipe"))?;
        let mut line = String::new();
        timeout(
            Duration::from_secs(60),
            BufReader::new(stdout.take(16 * 1024)).read_line(&mut line),
        )
        .await
        .map_err(|_| ClientError::Timeout)??;
        let address: LocalEndpoint = serde_json::from_str(&line).map_err(|_| {
            ClientError::Malformed("local server did not report an IPC endpoint".into())
        })?;
        if child.id() != Some(address.pid) {
            return Err(protocol_violation("local server PID mismatch"));
        }
        Ok(Self { child, address })
    }

    pub fn pid(&self) -> u32 {
        self.address.pid
    }

    pub fn has_exited(&mut self) -> io::Result<bool> {
        self.child.try_wait().map(|status| status.is_some())
    }

    /// Every window owns a separate stream, even when projecting the same
    /// session. A broken stream can be replaced without losing live PTYs.
    pub async fn connect(&mut self) -> Result<Client, ClientError> {
        let start = Instant::now();
        let stream = loop {
            if self.has_exited()? {
                return Err(ClientError::Closed);
            }
            #[cfg(windows)]
            let opened =
                tokio::net::windows::named_pipe::ClientOptions::new().open(&self.address.endpoint);
            #[cfg(unix)]
            let opened = tokio::net::UnixStream::connect(&self.address.endpoint).await;
            match opened {
                Ok(stream) => break stream,
                Err(error) if start.elapsed() >= DEFAULT_HANDSHAKE_TIMEOUT => {
                    return Err(error.into());
                }
                Err(_) => sleep(Duration::from_millis(15)).await,
            }
        };
        let (mut client, welcome) = Client::connect(stream, ClientIdentity::default()).await?;
        if welcome.server_version != env!("CARGO_PKG_VERSION")
            || ![CAPABILITY_LOCAL, CAPABILITY_TREE]
                .iter()
                .all(|cap| welcome.capabilities.iter().any(|c| c == cap))
        {
            return Err(protocol_violation(format!(
                "incompatible local server {}",
                welcome.server_version
            )));
        }
        client.health().await?;
        client.local = true;
        Ok(client)
    }

    pub async fn shutdown(mut self) -> io::Result<ExitStatus> {
        drop(self.child.stdin.take());
        self.child.wait().await
    }
}
