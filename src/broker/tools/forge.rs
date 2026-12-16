//! The Tools that reach a Forge: pull requests, checks, workflows and issues
//! (ADRs 0112 and 0125). Each is described once here — who is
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
mod workflows;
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
    ListWorkflows,
    ListWorkflowRuns,
    ReadWorkflowRun,
    ReadWorkflowLogs,
    DispatchWorkflow,
    RerunWorkflowRun,
    WatchWorkflowRun,
    UnwatchWorkflowRun,
    ListWatches,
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

/// What is said of a Tool beside which caller may have it, which its
/// [`ForgeAct`] decides.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Trait {
    /// It only reads, changing nothing Shaman holds and nothing on a Forge.
    Reads,
    /// It may undo or replace what was there, rather than only add to it.
    Undoes,
    /// Calling it twice alike does it twice.
    AddsEachTime,
    /// It has no Forge asked: it only reads or takes away what a Session
    /// links.
    AsksNoHost,
}

/// All there is to say of one Tool, its description and schema aside
/// ([`schemas`]).
struct Described {
    tool: ForgeTool,
    name: &'static str,
    title: &'static str,
    act: ForgeAct,
    traits: &'static [Trait],
}

impl Described {
    const fn new(
        tool: ForgeTool,
        name: &'static str,
        title: &'static str,
        act: ForgeAct,
        traits: &'static [Trait],
    ) -> Self {
        Self {
            tool,
            name,
            title,
            act,
            traits,
        }
    }
}

/// Every Tool, in the order they are listed, which is the order of
/// [`ForgeTool`] itself.
#[rustfmt::skip]
const TOOLS: [Described; 33] = [
    Described::new(ForgeTool::ReadPullRequest, "read_pull_request", "Read pull request", ForgeAct::Read, &[Trait::Reads]),
    Described::new(ForgeTool::ListPullRequests, "list_pull_requests", "List pull requests", ForgeAct::List, &[Trait::Reads]),
    Described::new(ForgeTool::CreatePullRequest, "create_pull_request", "Create pull request", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::UpdatePullRequest, "update_pull_request", "Update pull request", ForgeAct::Write, &[Trait::Undoes]),
    Described::new(ForgeTool::RespondToPullRequest, "respond_to_pull_request", "Respond to pull request", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::ReviewPullRequest, "review_pull_request", "Review pull request", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::MergePullRequest, "merge_pull_request", "Merge pull request", ForgeAct::Write, &[Trait::Undoes]),
    Described::new(ForgeTool::LinkPullRequest, "link_pull_request", "Link pull request", ForgeAct::Link, &[]),
    Described::new(ForgeTool::LinkPullRequests, "link_pull_requests", "Link pull requests", ForgeAct::Link, &[]),
    Described::new(ForgeTool::UnlinkPullRequest, "unlink_pull_request", "Unlink pull request", ForgeAct::Link, &[Trait::Undoes, Trait::AsksNoHost]),
    Described::new(ForgeTool::ListSessionPullRequests, "list_session_pull_requests", "List linked pull requests", ForgeAct::Link, &[Trait::Reads, Trait::AsksNoHost]),
    Described::new(ForgeTool::WatchPullRequest, "watch_pull_request", "Watch pull request", ForgeAct::Watch, &[]),
    Described::new(ForgeTool::UnwatchPullRequest, "unwatch_pull_request", "Stop watching pull request", ForgeAct::Watch, &[Trait::AsksNoHost]),
    Described::new(ForgeTool::ReadCiLogs, "read_ci_logs", "Read check logs", ForgeAct::Read, &[Trait::Reads]),
    Described::new(ForgeTool::RerunCiChecks, "rerun_ci_checks", "Run checks again", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::ListWorkflows, "list_workflows", "List workflows", ForgeAct::List, &[Trait::Reads]),
    Described::new(ForgeTool::ListWorkflowRuns, "list_workflow_runs", "List workflow runs", ForgeAct::List, &[Trait::Reads]),
    Described::new(ForgeTool::ReadWorkflowRun, "read_workflow_run", "Read workflow run", ForgeAct::Read, &[Trait::Reads]),
    Described::new(ForgeTool::ReadWorkflowLogs, "read_workflow_logs", "Read workflow logs", ForgeAct::Read, &[Trait::Reads]),
    Described::new(ForgeTool::DispatchWorkflow, "dispatch_workflow", "Dispatch workflow", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::RerunWorkflowRun, "rerun_workflow_run", "Rerun workflow", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::WatchWorkflowRun, "watch_workflow_run", "Watch workflow run", ForgeAct::Watch, &[]),
    Described::new(ForgeTool::UnwatchWorkflowRun, "unwatch_workflow_run", "Stop watching workflow run", ForgeAct::Watch, &[Trait::AsksNoHost]),
    Described::new(ForgeTool::ListWatches, "list_watches", "List watches", ForgeAct::Watch, &[Trait::Reads, Trait::AsksNoHost]),
    Described::new(ForgeTool::ListIssues, "list_issues", "List issues", ForgeAct::List, &[Trait::Reads]),
    Described::new(ForgeTool::ReadIssue, "read_issue", "Read issue", ForgeAct::Read, &[Trait::Reads]),
    Described::new(ForgeTool::CreateIssue, "create_issue", "Create issue", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::UpdateIssue, "update_issue", "Update issue", ForgeAct::Write, &[Trait::Undoes]),
    Described::new(ForgeTool::CommentOnIssue, "comment_on_issue", "Comment on issue", ForgeAct::Write, &[Trait::AddsEachTime]),
    Described::new(ForgeTool::SetIssueState, "set_issue_state", "Set issue state", ForgeAct::Write, &[Trait::Undoes]),
    Described::new(ForgeTool::LinkIssue, "link_issue", "Link issue", ForgeAct::Link, &[]),
    Described::new(ForgeTool::UnlinkIssue, "unlink_issue", "Unlink issue", ForgeAct::Link, &[Trait::Undoes, Trait::AsksNoHost]),
    Described::new(ForgeTool::ListSessionIssues, "list_session_issues", "List linked issues", ForgeAct::Link, &[Trait::Reads, Trait::AsksNoHost]),
];

impl ForgeTool {
    /// Every one, in the order they are listed.
    pub(in crate::broker) const ALL: [Self; TOOLS.len()] = {
        let mut all = [TOOLS[0].tool; TOOLS.len()];
        let mut at = 0;
        while at < all.len() {
            all[at] = TOOLS[at].tool;
            at += 1;
        }
        all
    };

    const fn described(self) -> &'static Described {
        &TOOLS[self as usize]
    }

    pub(in crate::broker) const fn name(self) -> &'static str {
        self.described().name
    }

    pub(in crate::broker) const fn title(self) -> &'static str {
        self.described().title
    }

    pub(in crate::broker) const fn act(self) -> ForgeAct {
        self.described().act
    }

    /// Whether it changes anything on a Forge.
    pub(in crate::broker) fn changes_a_forge(self) -> bool {
        self.act() == ForgeAct::Write
    }

    const fn is(self, of: Trait) -> bool {
        let traits = self.described().traits;
        let mut at = 0;
        while at < traits.len() {
            if traits[at] as u8 == of as u8 {
                return true;
            }
            at += 1;
        }
        false
    }

    /// What the Tool is to a Sidekick held to a limit (ADR-0107): it reads
    /// and lists on this Server alone, and changes nothing anywhere, neither
    /// on a Forge nor what a Session links or watches.
    pub(super) const fn while_held(self) -> super::held_sidekicks::WhileHeld {
        use super::held_sidekicks::WhileHeld;
        match self {
            Self::ListWatches
            | Self::ListWorkflows
            | Self::ListWorkflowRuns
            | Self::ReadWorkflowRun
            | Self::ReadWorkflowLogs => WhileHeld::Stays,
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
            | Self::WatchWorkflowRun
            | Self::UnwatchWorkflowRun
            | Self::WatchPullRequest
            | Self::UnwatchPullRequest => WhileHeld::Refused(UsersAlone::Links),
            Self::CreatePullRequest
            | Self::UpdatePullRequest
            | Self::RespondToPullRequest
            | Self::ReviewPullRequest
            | Self::MergePullRequest
            | Self::DispatchWorkflow
            | Self::RerunWorkflowRun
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

    /// Workflow reads use this server's sign-in. The pairing wire carries
    /// session watch controls, while raw Actions reads stay on the server.
    pub(in crate::broker) const fn takes_origin(self) -> bool {
        self.is_a_sidekicks()
            && !matches!(
                self,
                Self::ListWorkflows
                    | Self::ListWorkflowRuns
                    | Self::ReadWorkflowRun
                    | Self::ReadWorkflowLogs
            )
    }

    /// Whether a caller offered what `profile` offers may call the Tool.
    pub(in crate::broker) const fn is_offered_to(self, profile: BrokerProfile) -> bool {
        let forge = profile.forge();
        match profile.role() {
            BrokerRole::Sidekick => {
                forge.peers_read
                    && ((forge.hosts && self.is_a_sidekicks())
                        || (forge.remotes && self.takes_origin()))
            }
            BrokerRole::Agent | BrokerRole::PeersSubagent => {
                let subagent =
                    forge.subagent || matches!(profile.role(), BrokerRole::PeersSubagent);
                forge.hosts
                    && forge.peers_read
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
        } else if !forge.peers_read {
            format!(
                "{name} is not offered: this is work for a device paired with this server, \
                 which is not allowed to read GitHub here. Tell the user what you would have read."
            )
        } else if self.act() == ForgeAct::Write && !forge.peers_write {
            format!(
                "{name} is not offered: this is work for a device paired with this server, \
                 which is not allowed to change GitHub here. Tell the user what you would have \
                 changed."
            )
        } else if let Some(ceiling) = forge.held_to {
            format!(
                "{name} is not offered: this is work for a device paired with this server, \
                 which may have its agents run no further than `{}` here, and only an agent \
                 running unrestricted changes anything on GitHub through Shaman unasked. Tell \
                 the user what you would have changed.",
                ceiling.wire_name()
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
        } else if !forge.pinned {
            format!(
                "{name} is not offered: your workspace's upstream and origin are not what they \
                 were when your session began, or the session above it, and only what they were \
                 then may be changed. A new session takes the change up, so tell the user."
            )
        } else {
            format!(
                "{name} is not offered: the user's `broker.forgeWrites` setting is \
                 noMergeOrApprove, so merging is left to them."
            )
        })
    }

    pub(in crate::broker) const fn is_read_only(self) -> bool {
        self.is(Trait::Reads)
    }

    pub(in crate::broker) const fn is_destructive(self) -> bool {
        self.is(Trait::Undoes)
    }

    pub(in crate::broker) const fn is_idempotent(self) -> bool {
        !self.is(Trait::AddsEachTime)
    }

    pub(in crate::broker) const fn is_open_world(self) -> bool {
        !self.is(Trait::AsksNoHost)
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
            ForgeTool::UnlinkPullRequest => self.unlink_pull_request(&asked).await,
            ForgeTool::ListSessionPullRequests => self.list_session_pull_requests(&asked).await,
            ForgeTool::WatchPullRequest => self.watch_pull_request(services, &asked).await,
            ForgeTool::UnwatchPullRequest => self.unwatch_pull_request(&asked).await,
            ForgeTool::ListWorkflows => self.list_workflows(services, &asked).await,
            ForgeTool::ListWorkflowRuns => self.list_workflow_runs(services, &asked).await,
            ForgeTool::ReadWorkflowRun => self.read_workflow_run(services, &asked).await,
            ForgeTool::ReadWorkflowLogs => self.read_workflow_logs(services, &asked).await,
            ForgeTool::DispatchWorkflow => self.dispatch_workflow(services, &asked).await,
            ForgeTool::RerunWorkflowRun => self.rerun_workflow_run(services, &asked).await,
            ForgeTool::WatchWorkflowRun => self.watch_workflow_run(services, &asked).await,
            ForgeTool::UnwatchWorkflowRun => self.unwatch_workflow_run(&asked),
            ForgeTool::ListWatches => self.list_watches(&asked),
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
    use crate::protocol::PostureCeiling;

    /// A Tool is found in the table by its own place in the enum.
    #[test]
    fn the_table_describes_each_tool_at_its_own_place() {
        for (at, described) in TOOLS.iter().enumerate() {
            assert_eq!(described.tool as usize, at, "{}", described.name);
        }
    }

    /// A caller's reach where nothing withholds anything.
    const WHOLE: ForgeReach = ForgeReach {
        hosts: true,
        remotes: false,
        own_repository: true,
        pinned: true,
        subagent: false,
        writes: BrokerForgeWrites::Full,
        read_only: false,
        held_to: None,
        peers_read: true,
        peers_write: true,
    };

    const READS: [&str; 5] = [
        "read_workflow_run",
        "read_workflow_logs",
        "read_pull_request",
        "read_ci_logs",
        "read_issue",
    ];
    const LISTS: [&str; 4] = [
        "list_workflow_runs",
        "list_workflows",
        "list_pull_requests",
        "list_issues",
    ];
    const LINKS: [&str; 7] = [
        "link_pull_request",
        "link_pull_requests",
        "unlink_pull_request",
        "list_session_pull_requests",
        "link_issue",
        "unlink_issue",
        "list_session_issues",
    ];
    const WATCHES: [&str; 5] = [
        "watch_workflow_run",
        "unwatch_workflow_run",
        "list_watches",
        "watch_pull_request",
        "unwatch_pull_request",
    ];
    const WRITES: [&str; 11] = [
        "dispatch_workflow",
        "rerun_workflow_run",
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
        let held = ForgeReach {
            held_to: Some(PostureCeiling::Routine),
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
                "one whose workspace's remotes are not those it was pinned to",
                agent(ForgeReach {
                    pinned: false,
                    ..WHOLE
                }),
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
            // Work a paired device holds below unrestricted changes nothing
            // on a Forge, whoever asks it there (ADR-0107).
            (
                "a peer's subagent held to its ceiling",
                BrokerProfile::new(PeersSubagent, true).reaching(held),
                all(&[&READS, &LISTS]),
            ),
            (
                "a session a held peer's words are in",
                agent(held),
                all(reading),
            ),
            // And only as far as each such Peer may reach GitHub itself.
            (
                "work for a peer that may not change github",
                agent(ForgeReach {
                    peers_write: false,
                    ..WHOLE
                }),
                all(reading),
            ),
            (
                "work for a peer that may not read github",
                agent(ForgeReach {
                    peers_read: false,
                    peers_write: false,
                    ..WHOLE
                }),
                Vec::new(),
            ),
            (
                "a sidekick a peer that may not read github wrote to",
                BrokerProfile::new(Sidekick, true).reaching(ForgeReach {
                    peers_read: false,
                    ..paired
                }),
                Vec::new(),
            ),
            (
                "one a peer holds to nothing",
                agent(ForgeReach {
                    held_to: None,
                    ..held
                }),
                all(&[&READS, &LISTS, &LINKS, &WATCHES, &WRITES, &MERGE]),
            ),
            (
                "a sidekick",
                BrokerProfile::new(Sidekick, true).reaching(WHOLE),
                all(&[&READS, &LISTS, &LINKS]),
            ),
            (
                "a sidekick that may do everything else",
                BrokerProfile::new(Sidekick, false).reaching(paired),
                all(&[
                    &[
                        "read_pull_request",
                        "read_ci_logs",
                        "read_issue",
                        "list_pull_requests",
                        "list_issues",
                    ],
                    &LINKS,
                ]),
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
            33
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
                    held_to: Some(PostureCeiling::Contained),
                    ..WHOLE
                },
                "no further than `contained`",
            ),
            (
                ForgeReach {
                    peers_write: false,
                    ..WHOLE
                },
                "not allowed to change GitHub here",
            ),
            (
                ForgeReach {
                    peers_read: false,
                    ..WHOLE
                },
                "not allowed to read GitHub here",
            ),
            (
                ForgeReach {
                    pinned: false,
                    ..WHOLE
                },
                "when your session began",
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
                assert_eq!(
                    takes(sidekick, "origin"),
                    tool.takes_origin(),
                    "{}",
                    tool.name()
                );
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
