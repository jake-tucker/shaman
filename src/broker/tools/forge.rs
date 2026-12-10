//! The Tools that reach a Forge: pull requests, the checks they run, and
//! issues (ADR-0112). Twenty-four of them, each described once here — who is
//! offered it, what it takes, and what it does to what it reaches — and
//! answered in the modules beneath: reading ([`reading`]), changing
//! ([`writing`]), a Session's links and Watches ([`links`]), and issues
//! ([`issues`]).
//!
//! Every Provider runs the Broker's Tools without asking (ADR-0043), so what
//! an Agent may change on a Forge is decided here, by the Server, at every
//! call: by what it is — a Sidekick changes nothing, a Subagent holds no link
//! and no Watch — by `broker.forgeWrites`, by its Session's Approval Posture
//! and that of every Session above it, and by whose repository it is. A Tool
//! an Agent may not call is not listed to it either, but the listing is a
//! courtesy: [`BrokerTools::may_write`] asks it all again just before a host
//! is asked to change anything, however long the call took to get there.

mod arguments;
mod issues;
mod links;
mod reading;
mod schemas;
mod telling;
mod writing;

pub(super) use telling::{
    linked_issue, linked_issue_key, linked_pull_request, linked_pull_request_key, links_note,
};

use serde_json::{Map, Value};

use super::{BrokerCaller, BrokerTool, BrokerTools, ToolCall, ToolRefusal};
use crate::{
    broker::{BrokerProfile, BrokerRole},
    issues::IssueTrackers,
    protocol::BrokerForgeWrites,
    server::{GitActions, PullRequests},
    sessions::UsersAlone,
};

/// One Tool reaching a Forge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::broker) enum ForgeTool {
    ReadPullRequest,
    ListPullRequests,
    CreatePullRequest,
    UpdatePullRequest,
    RespondToPullRequest,
    ReviewPullRequest,
    MergePullRequest,
    LinkPullRequest,
    LinkPullRequests,
    UnlinkPullRequest,
    ListSessionPullRequests,
    WatchPullRequest,
    UnwatchPullRequest,
    ReadCiLogs,
    RerunCiChecks,
    ListIssues,
    ReadIssue,
    CreateIssue,
    UpdateIssue,
    CommentOnIssue,
    SetIssueState,
    LinkIssue,
    UnlinkIssue,
    ListSessionIssues,
}

/// What a Tool does, as far as who may call it goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::broker) enum ForgeAct {
    /// Reads one thing, wherever it is.
    Read,
    /// Lists a repository's, or a Workspace's.
    List,
    /// Changes or reads what a Session links, and nothing on a Forge.
    Link,
    /// Starts or stops a Watch of the caller's own Session.
    Watch,
    /// Changes something on a Forge.
    Write,
}

impl ForgeTool {
    /// Every one, in the order they are listed.
    pub(in crate::broker) const ALL: [Self; 24] = [
        Self::ReadPullRequest,
        Self::ListPullRequests,
        Self::CreatePullRequest,
        Self::UpdatePullRequest,
        Self::RespondToPullRequest,
        Self::ReviewPullRequest,
        Self::MergePullRequest,
        Self::LinkPullRequest,
        Self::LinkPullRequests,
        Self::UnlinkPullRequest,
        Self::ListSessionPullRequests,
        Self::WatchPullRequest,
        Self::UnwatchPullRequest,
        Self::ReadCiLogs,
        Self::RerunCiChecks,
        Self::ListIssues,
        Self::ReadIssue,
        Self::CreateIssue,
        Self::UpdateIssue,
        Self::CommentOnIssue,
        Self::SetIssueState,
        Self::LinkIssue,
        Self::UnlinkIssue,
        Self::ListSessionIssues,
    ];

    pub(in crate::broker) const fn name(self) -> &'static str {
        match self {
            Self::ReadPullRequest => "read_pull_request",
            Self::ListPullRequests => "list_pull_requests",
            Self::CreatePullRequest => "create_pull_request",
            Self::UpdatePullRequest => "update_pull_request",
            Self::RespondToPullRequest => "respond_to_pull_request",
            Self::ReviewPullRequest => "review_pull_request",
            Self::MergePullRequest => "merge_pull_request",
            Self::LinkPullRequest => "link_pull_request",
            Self::LinkPullRequests => "link_pull_requests",
            Self::UnlinkPullRequest => "unlink_pull_request",
            Self::ListSessionPullRequests => "list_session_pull_requests",
            Self::WatchPullRequest => "watch_pull_request",
            Self::UnwatchPullRequest => "unwatch_pull_request",
            Self::ReadCiLogs => "read_ci_logs",
            Self::RerunCiChecks => "rerun_ci_checks",
            Self::ListIssues => "list_issues",
            Self::ReadIssue => "read_issue",
            Self::CreateIssue => "create_issue",
            Self::UpdateIssue => "update_issue",
            Self::CommentOnIssue => "comment_on_issue",
            Self::SetIssueState => "set_issue_state",
            Self::LinkIssue => "link_issue",
            Self::UnlinkIssue => "unlink_issue",
            Self::ListSessionIssues => "list_session_issues",
        }
    }

    pub(in crate::broker) const fn title(self) -> &'static str {
        match self {
            Self::ReadPullRequest => "Read pull request",
            Self::ListPullRequests => "List pull requests",
            Self::CreatePullRequest => "Create pull request",
            Self::UpdatePullRequest => "Update pull request",
            Self::RespondToPullRequest => "Respond to pull request",
            Self::ReviewPullRequest => "Review pull request",
            Self::MergePullRequest => "Merge pull request",
            Self::LinkPullRequest => "Link pull request",
            Self::LinkPullRequests => "Link pull requests",
            Self::UnlinkPullRequest => "Unlink pull request",
            Self::ListSessionPullRequests => "List linked pull requests",
            Self::WatchPullRequest => "Watch pull request",
            Self::UnwatchPullRequest => "Stop watching pull request",
            Self::ReadCiLogs => "Read check logs",
            Self::RerunCiChecks => "Run checks again",
            Self::ListIssues => "List issues",
            Self::ReadIssue => "Read issue",
            Self::CreateIssue => "Create issue",
            Self::UpdateIssue => "Update issue",
            Self::CommentOnIssue => "Comment on issue",
            Self::SetIssueState => "Set issue state",
            Self::LinkIssue => "Link issue",
            Self::UnlinkIssue => "Unlink issue",
            Self::ListSessionIssues => "List linked issues",
        }
    }

    pub(in crate::broker) const fn act(self) -> ForgeAct {
        match self {
            Self::ReadPullRequest | Self::ReadCiLogs | Self::ReadIssue => ForgeAct::Read,
            Self::ListPullRequests | Self::ListIssues => ForgeAct::List,
            Self::LinkPullRequest
            | Self::LinkPullRequests
            | Self::UnlinkPullRequest
            | Self::ListSessionPullRequests
            | Self::LinkIssue
            | Self::UnlinkIssue
            | Self::ListSessionIssues => ForgeAct::Link,
            Self::WatchPullRequest | Self::UnwatchPullRequest => ForgeAct::Watch,
            Self::CreatePullRequest
            | Self::UpdatePullRequest
            | Self::RespondToPullRequest
            | Self::ReviewPullRequest
            | Self::MergePullRequest
            | Self::RerunCiChecks
            | Self::CreateIssue
            | Self::UpdateIssue
            | Self::CommentOnIssue
            | Self::SetIssueState => ForgeAct::Write,
        }
    }

    /// What the Tool is to a Sidekick held to a limit (ADR-0107): it reads
    /// and lists on this Server alone, and changes nothing anywhere, neither
    /// on a Forge nor what a Session links or watches.
    pub(super) const fn while_held(self) -> super::held_sidekicks::WhileHeld {
        use super::held_sidekicks::WhileHeld;
        match self {
            Self::ListIssues => WhileHeld::ListsHereAlone,
            Self::ReadPullRequest
            | Self::ReadCiLogs
            | Self::ReadIssue
            | Self::ListPullRequests
            | Self::ListSessionPullRequests
            | Self::ListSessionIssues => WhileHeld::HereAlone,
            Self::LinkPullRequest
            | Self::LinkPullRequests
            | Self::UnlinkPullRequest
            | Self::LinkIssue
            | Self::UnlinkIssue
            | Self::WatchPullRequest
            | Self::UnwatchPullRequest => WhileHeld::Refused(UsersAlone::Links),
            Self::CreatePullRequest
            | Self::UpdatePullRequest
            | Self::RespondToPullRequest
            | Self::ReviewPullRequest
            | Self::MergePullRequest
            | Self::RerunCiChecks
            | Self::CreateIssue
            | Self::UpdateIssue
            | Self::CommentOnIssue
            | Self::SetIssueState => WhileHeld::Refused(UsersAlone::ForgeWrites),
        }
    }

    /// Whether the Tool is one a Sidekick is offered: it reads, lists and
    /// links, and changes nothing on a Forge.
    pub(in crate::broker) const fn is_a_sidekicks(self) -> bool {
        matches!(self.act(), ForgeAct::Read | ForgeAct::List | ForgeAct::Link)
    }

    /// Whether a caller offered what `profile` offers may call the Tool.
    pub(in crate::broker) const fn is_offered_to(self, profile: BrokerProfile) -> bool {
        let forge = profile.forge();
        match profile.role() {
            BrokerRole::Sidekick => (forge.hosts || forge.remotes) && self.is_a_sidekicks(),
            BrokerRole::Agent | BrokerRole::PeersSubagent => {
                let subagent =
                    forge.subagent || matches!(profile.role(), BrokerRole::PeersSubagent);
                forge.hosts
                    && match self.act() {
                        ForgeAct::Read => true,
                        ForgeAct::List => forge.own_repository || profile.reaches_directories(),
                        ForgeAct::Link | ForgeAct::Watch => !subagent,
                        ForgeAct::Write => {
                            forge.may_write()
                                && (!matches!(self, Self::MergePullRequest) || forge.may_approve())
                        }
                    }
            }
        }
    }

    /// Why a caller `profile` offers nothing of the Tool may not call it, in
    /// words it can act on; none where the Tool is no business of a caller of
    /// its kind, which is told of no such Tool at all.
    pub(in crate::broker) fn withheld(self, profile: BrokerProfile) -> Option<String> {
        let forge = profile.forge();
        let theirs = match profile.role() {
            BrokerRole::Sidekick => self.is_a_sidekicks(),
            BrokerRole::Agent | BrokerRole::PeersSubagent => {
                !forge.subagent || !matches!(self.act(), ForgeAct::Link | ForgeAct::Watch)
            }
        };
        if !theirs || self.is_offered_to(profile) {
            return None;
        }
        let name = self.name();
        Some(if !forge.hosts {
            format!(
                "{name} is not offered: every GitHub host is turned off in this server's settings, \
                 under Integrations."
            )
        } else if self.act() != ForgeAct::Write {
            format!(
                "{name} is not offered: your workspace has no repository on a GitHub host, and the \
                 user's `broker.crossWorkspaceSubagents` setting keeps you to it."
            )
        } else if forge.read_only {
            format!(
                "{name} is not offered: your session, or one above it, is read-only, so nothing on \
                 GitHub may be changed from it. Tell the user what you would have changed."
            )
        } else if matches!(forge.writes, BrokerForgeWrites::ReadOnly) {
            format!(
                "{name} is not offered: the user's `broker.forgeWrites` setting is readOnly, so \
                 agents may change nothing on GitHub through Shaman."
            )
        } else if !forge.own_repository {
            format!(
                "{name} is not offered: your workspace has no upstream or origin remote on a \
                 GitHub host, and only its own repositories may be changed."
            )
        } else {
            format!(
                "{name} is not offered: the user's `broker.forgeWrites` setting is \
                 noMergeOrApprove, so merging is left to them."
            )
        })
    }

    /// Whether the Tool only reads, changing nothing Shaman holds and nothing
    /// on a Forge.
    pub(in crate::broker) const fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::ReadPullRequest
                | Self::ListPullRequests
                | Self::ListSessionPullRequests
                | Self::ReadCiLogs
                | Self::ListIssues
                | Self::ReadIssue
                | Self::ListSessionIssues
        )
    }

    /// Whether the Tool may undo or replace what was there, rather than only
    /// add to it.
    pub(in crate::broker) const fn is_destructive(self) -> bool {
        matches!(
            self,
            Self::UpdatePullRequest
                | Self::MergePullRequest
                | Self::UpdateIssue
                | Self::SetIssueState
                | Self::UnlinkPullRequest
                | Self::UnlinkIssue
        )
    }

    /// Whether calling the Tool twice alike leaves what calling it once does.
    pub(in crate::broker) const fn is_idempotent(self) -> bool {
        !matches!(
            self,
            Self::CreatePullRequest
                | Self::RespondToPullRequest
                | Self::ReviewPullRequest
                | Self::RerunCiChecks
                | Self::CreateIssue
                | Self::CommentOnIssue
        )
    }

    /// Whether the Tool has a Forge asked: not where it only reads or takes
    /// away what a Session links.
    pub(in crate::broker) const fn is_open_world(self) -> bool {
        !matches!(
            self,
            Self::UnlinkPullRequest
                | Self::ListSessionPullRequests
                | Self::UnwatchPullRequest
                | Self::UnlinkIssue
                | Self::ListSessionIssues
        )
    }

    pub(in crate::broker) fn description(self, profile: BrokerProfile) -> String {
        schemas::description(self, profile)
    }

    pub(in crate::broker) fn input_schema(self, profile: BrokerProfile) -> Value {
        schemas::input_schema(self, profile)
    }
}

/// What the Tools reaching a Forge answer from.
#[derive(Clone)]
pub(super) struct ForgeServices {
    pub(super) pull_requests: PullRequests,
    pub(super) git_actions: GitActions,
    pub(super) issues: IssueTrackers,
}

/// A call of `tool`: what it gives, by the arguments its caller is offered.
pub(super) struct Asked<'a> {
    pub(super) tool: ForgeTool,
    pub(super) call: &'a ToolCall,
    pub(super) given: arguments::Arguments<'a>,
}

impl BrokerTools {
    /// Answers one call of a Tool reaching a Forge.
    pub(super) async fn forge_tool(
        &self,
        tool: ForgeTool,
        call: ToolCall,
    ) -> Result<Value, ToolRefusal> {
        let Some(services) = &self.forge else {
            return Err(ToolRefusal::new("This server reaches no GitHub host."));
        };
        let asked = Asked {
            tool,
            call: &call,
            given: arguments::Arguments::of(tool, call.profile, &call.arguments)?,
        };
        match tool {
            ForgeTool::ReadPullRequest => self.read_pull_request(services, &asked).await,
            ForgeTool::ListPullRequests => self.list_pull_requests(services, &asked).await,
            ForgeTool::ReadCiLogs => self.read_ci_logs(services, &asked).await,
            ForgeTool::CreatePullRequest => self.create_pull_request(services, &asked).await,
            ForgeTool::UpdatePullRequest => self.update_pull_request(services, &asked).await,
            ForgeTool::RespondToPullRequest => self.respond_to_pull_request(services, &asked).await,
            ForgeTool::ReviewPullRequest => self.review_pull_request(services, &asked).await,
            ForgeTool::MergePullRequest => self.merge_pull_request(services, &asked).await,
            ForgeTool::RerunCiChecks => self.rerun_ci_checks(services, &asked).await,
            ForgeTool::LinkPullRequest => self.link_pull_request(services, &asked).await,
            ForgeTool::LinkPullRequests => self.link_pull_requests(services, &asked).await,
            ForgeTool::UnlinkPullRequest => self.unlink_pull_request(services, &asked).await,
            ForgeTool::ListSessionPullRequests => self.list_session_pull_requests(&asked).await,
            ForgeTool::WatchPullRequest => self.watch_pull_request(services, &asked).await,
            ForgeTool::UnwatchPullRequest => self.unwatch_pull_request(services, &asked).await,
            ForgeTool::ListIssues => self.list_issues(services, &asked).await,
            ForgeTool::ReadIssue => self.read_issue(services, &asked).await,
            ForgeTool::CreateIssue => self.create_issue(services, &asked).await,
            ForgeTool::UpdateIssue => self.update_issue(services, &asked).await,
            ForgeTool::CommentOnIssue => self.comment_on_issue(services, &asked).await,
            ForgeTool::SetIssueState => self.set_issue_state(services, &asked).await,
            ForgeTool::LinkIssue => self.link_issue(services, &asked).await,
            ForgeTool::UnlinkIssue => self.unlink_issue(services, &asked).await,
            ForgeTool::ListSessionIssues => self.list_session_issues(&asked).await,
        }
    }

    /// Whether the caller of `asked` may change something on a Forge, read
    /// now and not as its call began: what every Tool that changes anything
    /// asks at once before it asks a host to. `approves` where the change is
    /// an approval or a merge.
    pub(super) async fn may_write(
        &self,
        asked: &Asked<'_>,
        approves: bool,
    ) -> Result<(), ToolRefusal> {
        self.may_still(asked.tool, asked.call.caller, approves)
            .await
    }

    /// Whether `caller` may change something on a Forge by `tool`, as
    /// [`Self::may_write`] says it, for what outlives the call.
    pub(super) async fn may_still(
        &self,
        tool: ForgeTool,
        caller: BrokerCaller,
        approves: bool,
    ) -> Result<(), ToolRefusal> {
        let profile = self.profile(caller).await;
        if !tool.is_offered_to(profile) {
            return Err(ToolRefusal::new(tool.withheld(profile).unwrap_or_else(
                || format!("{} is not offered to you.", tool.name()),
            )));
        }
        if approves && !profile.forge().may_approve() {
            return Err(ToolRefusal::new(NO_APPROVING));
        }
        Ok(())
    }
}

/// What an Agent approving a pull request is told where it may not.
const NO_APPROVING: &str = "The user's `broker.forgeWrites` setting is noMergeOrApprove, so \
     approving is left to them; review with the verdict `comment` or `request_changes` instead.";

/// Whether any Tool reaching a Forge is offered to a caller `profile` offers.
pub(in crate::broker) fn any_offered(profile: BrokerProfile) -> bool {
    ForgeTool::ALL
        .iter()
        .any(|tool| tool.is_offered_to(profile))
}

/// The arguments the Tool `tool` takes of a caller `profile` offers, as its
/// schema names them: the one list of them there is.
fn taken(tool: ForgeTool, profile: BrokerProfile) -> Vec<String> {
    let schema = schemas::input_schema(tool, profile);
    schema["properties"]
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .cloned()
        .collect()
}

impl From<ForgeTool> for BrokerTool {
    fn from(tool: ForgeTool) -> Self {
        Self::Forge(tool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::access::ForgeReach;

    /// A caller's reach where nothing withholds anything.
    const WHOLE: ForgeReach = ForgeReach {
        hosts: true,
        remotes: false,
        own_repository: true,
        subagent: false,
        writes: BrokerForgeWrites::Full,
        read_only: false,
    };

    const READS: [&str; 3] = ["read_pull_request", "read_ci_logs", "read_issue"];
    const LISTS: [&str; 2] = ["list_pull_requests", "list_issues"];
    const LINKS: [&str; 7] = [
        "link_pull_request",
        "link_pull_requests",
        "unlink_pull_request",
        "list_session_pull_requests",
        "link_issue",
        "unlink_issue",
        "list_session_issues",
    ];
    const WATCHES: [&str; 2] = ["watch_pull_request", "unwatch_pull_request"];
    const WRITES: [&str; 9] = [
        "create_pull_request",
        "update_pull_request",
        "respond_to_pull_request",
        "review_pull_request",
        "rerun_ci_checks",
        "create_issue",
        "update_issue",
        "comment_on_issue",
        "set_issue_state",
    ];
    const MERGE: [&str; 1] = ["merge_pull_request"];

    fn offered(profile: BrokerProfile) -> Vec<&'static str> {
        let mut names = ForgeTool::ALL
            .into_iter()
            .filter(|tool| tool.is_offered_to(profile))
            .map(ForgeTool::name)
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    }

    fn all(groups: &[&[&'static str]]) -> Vec<&'static str> {
        let mut names = groups.concat();
        names.sort_unstable();
        names
    }

    /// Every Tool against every kind of caller: what is offered to each, and
    /// so what may be called, is this table and nothing else.
    #[test]
    fn each_caller_is_offered_what_it_may_do_and_no_more() {
        use BrokerRole::{Agent, PeersSubagent, Sidekick};
        let agent = |forge| BrokerProfile::new(Agent, true).reaching(forge);
        let confined = |forge| BrokerProfile::new(Agent, false).reaching(forge);
        let subagent = ForgeReach {
            subagent: true,
            ..WHOLE
        };
        let with = |writes| ForgeReach { writes, ..WHOLE };
        let read_only = ForgeReach {
            read_only: true,
            ..WHOLE
        };
        let no_repository = ForgeReach {
            own_repository: false,
            ..WHOLE
        };
        let off = ForgeReach {
            hosts: false,
            ..WHOLE
        };
        let paired = ForgeReach {
            hosts: false,
            remotes: true,
            ..WHOLE
        };
        let reading = &[&READS[..], &LISTS, &LINKS, &WATCHES];
        for (who, profile, expected) in [
            (
                "a workspace's agent",
                agent(WHOLE),
                all(&[&READS, &LISTS, &LINKS, &WATCHES, &WRITES, &MERGE]),
            ),
            (
                "one held to its workspace",
                confined(WHOLE),
                all(&[&READS, &LISTS, &LINKS, &WATCHES, &WRITES, &MERGE]),
            ),
            (
                "one that may not merge",
                agent(with(BrokerForgeWrites::NoMergeOrApprove)),
                all(&[&READS, &LISTS, &LINKS, &WATCHES, &WRITES]),
            ),
            (
                "one that may write nothing",
                agent(with(BrokerForgeWrites::ReadOnly)),
                all(reading),
            ),
            (
                "one whose session is read-only",
                agent(read_only),
                all(reading),
            ),
            (
                "one whose workspace is on no forge",
                agent(no_repository),
                all(reading),
            ),
            (
                "one held to a workspace on no forge",
                confined(no_repository),
                all(&[&READS, &LINKS, &WATCHES]),
            ),
            (
                "a subagent",
                agent(subagent),
                all(&[&READS, &LISTS, &WRITES, &MERGE]),
            ),
            (
                "a read-only session's subagent",
                agent(ForgeReach {
                    read_only: true,
                    ..subagent
                }),
                all(&[&READS, &LISTS]),
            ),
            // Whatever else is said of it, a Peer's is a Subagent.
            (
                "a peer's subagent",
                BrokerProfile::new(PeersSubagent, true).reaching(WHOLE),
                all(&[&READS, &LISTS, &WRITES, &MERGE]),
            ),
            (
                "a sidekick",
                BrokerProfile::new(Sidekick, true).reaching(WHOLE),
                all(&[&READS, &LISTS, &LINKS]),
            ),
            (
                "a sidekick that may do everything else",
                BrokerProfile::new(Sidekick, false).reaching(paired),
                all(&[&READS, &LISTS, &LINKS]),
            ),
            (
                "a sidekick with every host off and no remote",
                BrokerProfile::new(Sidekick, true).reaching(off),
                Vec::new(),
            ),
            ("an agent with every host off", agent(off), Vec::new()),
            // A Remote's hosts are a Sidekick's alone to reach.
            ("an agent of a paired server", agent(paired), Vec::new()),
            (
                "one shaman cannot place",
                agent(ForgeReach::NONE),
                Vec::new(),
            ),
        ] {
            assert_eq!(offered(profile), expected, "{who}");
        }
        assert_eq!(
            READS.len() + LISTS.len() + LINKS.len() + WATCHES.len() + WRITES.len() + MERGE.len(),
            24
        );
    }

    #[test]
    fn a_tool_withheld_says_why_only_to_whom_it_might_be_offered() {
        let said = |tool: ForgeTool, role, forge: ForgeReach| {
            tool.withheld(BrokerProfile::new(role, false).reaching(forge))
        };
        let agent = BrokerRole::Agent;
        let merge = ForgeTool::MergePullRequest;
        for (forge, named) in [
            (
                ForgeReach {
                    writes: BrokerForgeWrites::NoMergeOrApprove,
                    ..WHOLE
                },
                "noMergeOrApprove",
            ),
            (
                ForgeReach {
                    writes: BrokerForgeWrites::ReadOnly,
                    ..WHOLE
                },
                "is readOnly",
            ),
            (
                ForgeReach {
                    read_only: true,
                    ..WHOLE
                },
                "read-only",
            ),
            (
                ForgeReach {
                    own_repository: false,
                    ..WHOLE
                },
                "upstream or origin",
            ),
            (
                ForgeReach {
                    hosts: false,
                    ..WHOLE
                },
                "turned off",
            ),
        ] {
            let why = said(merge, agent, forge).expect("it might be offered");
            assert!(why.contains(named), "{why}");
        }
        assert_eq!(said(merge, agent, WHOLE), None);
        assert_eq!(said(merge, BrokerRole::Sidekick, WHOLE), None);
        let subagent = ForgeReach {
            subagent: true,
            ..WHOLE
        };
        assert_eq!(said(ForgeTool::WatchPullRequest, agent, subagent), None);
    }

    /// Only a Sidekick is offered another server, and only a caller that
    /// reaches other Workspaces another of this one's.
    #[test]
    fn what_a_tool_takes_follows_its_caller() {
        let agent = BrokerProfile::new(BrokerRole::Agent, true).reaching(WHOLE);
        let confined = BrokerProfile::new(BrokerRole::Agent, false).reaching(WHOLE);
        let sidekick = BrokerProfile::new(BrokerRole::Sidekick, true).reaching(WHOLE);
        for tool in ForgeTool::ALL {
            let takes = |profile, argument: &str| {
                taken(tool, profile).iter().any(|taken| taken == argument)
            };
            assert!(!takes(agent, "origin"), "{}", tool.name());
            assert!(!takes(agent, "session_id"), "{}", tool.name());
            assert!(!takes(confined, "workspace_id"), "{}", tool.name());
            let reads = matches!(tool.act(), ForgeAct::Read | ForgeAct::List);
            assert_eq!(takes(agent, "workspace_id"), reads, "{}", tool.name());
            if tool.is_a_sidekicks() {
                assert!(takes(sidekick, "origin"), "{}", tool.name());
                assert_eq!(
                    takes(sidekick, "session_id"),
                    tool.act() == ForgeAct::Link,
                    "{}",
                    tool.name()
                );
            }
            let schema = tool.input_schema(agent);
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name());
            assert!(!tool.description(agent).is_empty());
        }
    }

    #[test]
    fn approving_is_neither_offered_nor_told_of_where_it_is_withheld() {
        let review = |writes| {
            let profile = BrokerProfile::new(BrokerRole::Agent, true)
                .reaching(ForgeReach { writes, ..WHOLE });
            (
                ForgeTool::ReviewPullRequest.input_schema(profile)["properties"]["verdict"]["enum"]
                    .clone(),
                ForgeTool::ReviewPullRequest.description(profile),
            )
        };
        let (verdicts, told) = review(BrokerForgeWrites::Full);
        assert_eq!(
            verdicts,
            serde_json::json!(["comment", "request_changes", "approve"])
        );
        assert!(told.contains("approve"));
        let (verdicts, told) = review(BrokerForgeWrites::NoMergeOrApprove);
        assert_eq!(verdicts, serde_json::json!(["comment", "request_changes"]));
        assert!(!told.contains("approve"), "{told}");
    }

    #[test]
    fn each_tool_says_what_it_does_to_what_it_reaches() {
        for tool in ForgeTool::ALL {
            let name = tool.name();
            assert!(
                !(tool.is_read_only() && (tool.is_destructive() || !tool.is_idempotent())),
                "{name}"
            );
            if tool.act() == ForgeAct::Write {
                assert!(!tool.is_read_only() && tool.is_open_world(), "{name}");
            }
        }
    }
}
