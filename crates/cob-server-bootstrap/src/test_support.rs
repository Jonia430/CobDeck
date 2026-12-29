//! Private staging area for opt-in Linux SSH tests. The active installation,
//! its lock and all user-owned sessions are outside this directory.
use super::{BootstrapError, ServerTransport, SshServerTransport, shell_quote};
use cob_ssh::SshControl;

pub struct IsolatedHost<'a> {
    transport: SshServerTransport<'a>,
    root: String,
}

impl<'a> IsolatedHost<'a> {
    pub async fn create(control: &'a SshControl) -> Result<Self, BootstrapError> {
        let transport = SshServerTransport::new(control);
        let home = transport.deployment_home().await?;
        let tmp = transport
            .exec(r#"mktemp -d "$PWD/.cobdeck-test.XXXXXXXXXX""#)
            .await?;
        let root = tmp.stdout.trim_end();
        let suffix = root
            .strip_prefix(&format!("{home}/.cobdeck-test."))
            .unwrap_or_default();
        if !tmp.success || suffix.len() != 10 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err(BootstrapError::Remote(
                "invalid isolated test directory".into(),
            ));
        }
        eprintln!("isolated test directory suffix {suffix}");
        Ok(Self {
            transport,
            root: root.to_owned(),
        })
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn transport(&self) -> &SshServerTransport<'a> {
        &self.transport
    }

    pub async fn wait_for_idle_exit(&self) -> Result<(), BootstrapError> {
        let locks = ["", "/runtime-v2", "/host-v1", "/service"]
            .map(|role| shell_quote(&format!("{}/.cobdeck{role}/state/server.lock", self.root)))
            .join(" ");
        let result = self.transport.exec(&format!(
            r#"for i in 1 2 3 4 5 6 7 8 9 10; do
                idle=1
                for lock in {locks}; do
                    if [ -f "$lock" ] && ! flock -n "$lock" true; then idle=0; fi
                done
                if [ "$idle" = 1 ]; then exit 0; fi
                sleep 1
            done
            exit 1"#
        )).await?;
        if !result.success {
            return Err(BootstrapError::Remote(
                "isolated daemon still owns its lock".into(),
            ));
        }
        Ok(())
    }

    pub async fn cleanup(self) -> Result<(), BootstrapError> {
        self.wait_for_idle_exit().await?;
        let result = self
            .transport
            .exec(&format!("rm -r -- {}", shell_quote(&self.root)))
            .await?;
        if !result.success {
            return Err(BootstrapError::Remote(
                "failed to remove isolated test directory".into(),
            ));
        }
        Ok(())
    }
}
