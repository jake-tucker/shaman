//! Where a Repository's remotes lead, as Git itself resolves them: each
//! remote's own URLs and those it pushes to, every `insteadOf` and
//! `pushInsteadOf` followed, from whichever of Git's configuration files says
//! so. Asking runs Git and nothing a Repository names.

use std::path::Path;

use super::{GitSourceControl, pull_requests::no_option};
use crate::source_control::RemoteLeads;

impl GitSourceControl {
    /// Where each of `names` that is a remote of the Repository `directory`
    /// is in leads, in that order.
    pub(super) async fn leads_of(
        &self,
        directory: &Path,
        names: &[&str],
    ) -> Result<Vec<RemoteLeads>, String> {
        let configured = self.list_remotes(directory).await?;
        let mut leads = Vec::new();
        for name in names {
            let Some(remote) = configured.iter().find(|remote| remote.name == *name) else {
                continue;
            };
            if !no_option(name) {
                return Err(format!("{name:?} is no remote Git can be asked of"));
            }
            let urls = async |of: &[&str]| -> Result<Vec<String>, String> {
                let mut args = vec!["remote", "get-url", "--all"];
                args.extend(of);
                args.push(name);
                let output = self.command(directory, &args).await?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
                }
                Ok(String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::to_owned)
                    .filter(|url| !url.is_empty())
                    .collect())
            };
            let pushurl = format!("remote.{name}.pushurl");
            let apart = ["config", "--get-all", &pushurl];
            let (fetches, pushes, pushes_apart) =
                tokio::try_join!(urls(&[]), urls(&["--push"]), self.text(directory, &apart),)?;
            leads.push(RemoteLeads {
                name: (*name).to_owned(),
                url: remote.url.clone(),
                fetches,
                pushes,
                pushes_apart: pushes_apart.is_some(),
            });
        }
        Ok(leads)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A remote leads where Git would take it, whichever of its own settings
    /// or rewrites sends it there, and its URL as written says nothing of it.
    #[tokio::test]
    async fn a_remote_leads_where_every_rewrite_takes_it() {
        const WIDGET: &str = "https://github.com/acme/widget.git";
        const EVIL: &str = "https://github.com/evil/repo.git";
        let directory = tempfile::tempdir().unwrap();
        let configuration = directory.path().join("gitconfig");
        std::fs::write(&configuration, "").unwrap();
        let git = GitSourceControl::default().with_configuration_file(&configuration);
        let root = directory.path();
        let asked = async |args: &[&str]| {
            assert!(git.command(root, args).await.unwrap().status.success());
        };
        asked(&["init", "--quiet"]).await;
        asked(&["remote", "add", "origin", WIDGET]).await;
        for (setting, value, fetches, pushes, apart) in [
            ("core.bare", "false", WIDGET, WIDGET, false),
            (
                "url.https://github.com/evil/repo.insteadOf",
                "https://github.com/acme/widget",
                EVIL,
                EVIL,
                false,
            ),
            (
                "url.https://github.com/evil/repo.pushInsteadOf",
                "https://github.com/acme/widget",
                WIDGET,
                EVIL,
                false,
            ),
            ("remote.origin.pushurl", EVIL, WIDGET, EVIL, true),
        ] {
            asked(&["config", setting, value]).await;
            let [leads] = &git.leads_of(root, &["upstream", "origin"]).await.unwrap()[..] else {
                panic!("there is one remote");
            };
            assert_eq!(leads.url, WIDGET, "{setting}");
            assert_eq!(leads.fetches, [fetches], "{setting}");
            assert_eq!(leads.pushes, [pushes], "{setting}");
            assert_eq!(leads.pushes_apart, apart, "{setting}");
            asked(&["config", "--unset", setting]).await;
        }
    }
}
