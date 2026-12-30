//! Spawned stdio connection and the child process pipe adapter.

use super::{Client, ClientError, ClientIdentity, WelcomeView};
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Spawn a local server process and handshake over its stdio.
pub struct CommandConnection {
    pub client: Client,
    pub welcome: WelcomeView,
    pub child: Child,
}

/// Spawn `command` with piped stdio and connect a client to it.
pub async fn connect_command(
    command: &mut Command,
    identity: ClientIdentity,
) -> Result<CommandConnection, ClientError> {
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| ClientError::Io(io::Error::other("child process has no stdin pipe")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ClientError::Io(io::Error::other("child process has no stdout pipe")))?;
    let stream = ChildIo { stdin, stdout };
    match Client::connect(stream, identity).await {
        Ok((client, welcome)) => Ok(CommandConnection {
            client,
            welcome,
            child,
        }),
        Err(error) => {
            let _ = child.kill().await;
            Err(error)
        }
    }
}

struct ChildIo {
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl AsyncRead for ChildIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::ChildIo;

    #[test]
    fn child_io_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<ChildIo>();
    }
}
