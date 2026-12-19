//! What a chat asks its running agent about itself, outside the
//! conversation, and the answers: its MCP servers (Orca's `/mcp` tray) and
//! the account's usage (`/usage`). Neutral: a driver that can ask makes the
//! line ([`crate::ChatDriver::control_line`]) and folds the answer into
//! [`crate::Transcript::replies`].

/// A question or an order for the running agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// How its MCP servers stand.
    McpStatus,
    /// Turn MCP server `server` on or off.
    McpToggle { server: String, enabled: bool },
    /// Connect to MCP server `server` again.
    McpReconnect { server: String },
    /// Sign in to MCP server `server` (OAuth).
    McpSignIn { server: String },
    /// Finish signing in to `server` with the address the browser ended on.
    McpCallback { server: String, url: String },
    /// The account's usage and limits, and this conversation's.
    Usage,
    /// Name this conversation after its messages, and save the name with it.
    Title { about: String },
    /// Think of a name for a conversation about `about` (a text, not what
    /// was said first), without saving it: [`Control::Rename`] does.
    TitleFor { about: String },
    /// Name this conversation `title`.
    Rename { title: String },
    /// What it runs at: its effort level and the rest.
    Settings,
    /// Stop the work running as task `task_id` (a subagent, a command).
    StopTask { task_id: String },
    /// How big its context window is (and how full): Claude names the size
    /// otherwise only as a turn ends, and a saved conversation not at all.
    /// Its answer is read by the context meter, not given as a reply.
    ContextUsage,
    /// Clear the conversation's goal (Codex's `/goal`).
    GoalClear,
    /// Pause its goal (`paused`) or take it up again (`active`).
    GoalStatus { status: String },
}

/// The agent's answer to a [`Control`].
#[derive(Debug, Clone, PartialEq)]
pub enum ControlReply {
    /// Its MCP servers.
    Mcp(Vec<McpServer>),
    /// An order on `server` (toggle, reconnect, callback) was carried out.
    McpDone {
        server: String,
    },
    /// Signing in to `server`: open `url` in the browser; `callback` when
    /// the agent waits for the address the browser ends on.
    McpSignIn {
        server: String,
        url: Option<String>,
        callback: bool,
    },
    Usage(Usage),
    /// The conversation's name; none when it gave none.
    Title(Option<String>),
    Settings(Settings),
    /// Task `task_id` was told to stop (its news tells when it has).
    Stopping {
        task_id: String,
    },
    /// It refused or failed `control`.
    Failed {
        control: Control,
        error: String,
    },
}

/// What the agent runs at, the user's own settings and the model's defaults counted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    pub effort: Option<String>,
    /// Claude's standing orchestration of subagents.
    pub ultracode: bool,
    pub ultracode_available: bool,
}

/// One of the agent's MCP servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub status: McpStatus,
    /// Where it is configured: `user`, `project`, `local`, `claudeai`,
    /// `plugin`, `dynamic`, ...
    pub source: String,
    /// The host it talks to, for one over HTTP.
    pub host: Option<String>,
    pub error: Option<String>,
    /// Its tools' names, once connected.
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpStatus {
    Connected,
    Pending,
    NeedsAuth,
    Failed,
    Disabled,
}

impl McpStatus {
    pub fn parse(s: &str) -> Self {
        match s {
            "connected" => Self::Connected,
            "needs-auth" => Self::NeedsAuth,
            "failed" => Self::Failed,
            "disabled" => Self::Disabled,
            _ => Self::Pending,
        }
    }
}

impl McpServer {
    /// The name shown: a plugin's `plugin:NAME:SERVER` as `SERVER`.
    pub fn display_name(&self) -> &str {
        self.name.rsplit(':').next().filter(|_| self.name.starts_with("plugin:")).unwrap_or(&self.name)
    }

    /// Where it is configured, in words.
    pub fn source_label(&self) -> String {
        match self.source.as_str() {
            "claudeai" => "claude.ai".to_owned(),
            "dynamic" => "Session".to_owned(),
            s => {
                let mut c = s.chars();
                c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
            },
        }
    }

    /// How it stands, in words: its tools when connected.
    pub fn status_line(&self) -> String {
        match self.status {
            McpStatus::Connected => match self.tools.len() {
                0 => "Connected".to_owned(),
                1 => "1 tool".to_owned(),
                n => format!("{n} tools"),
            },
            McpStatus::Pending => "Connecting…".to_owned(),
            McpStatus::NeedsAuth => "Needs sign-in".to_owned(),
            McpStatus::Failed => self.error.clone().filter(|e| !e.trim().is_empty()).unwrap_or_else(|| "Failed to connect".to_owned()),
            McpStatus::Disabled => "Disabled".to_owned(),
        }
    }
}

/// The account's usage limits and this conversation's spend.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    /// The plan (`max`, `pro`, ...), when told.
    pub plan: Option<String>,
    pub limits: Vec<UsageLimit>,
    /// This conversation.
    pub cost_usd: f64,
    pub lines_added: u64,
    pub lines_removed: u64,
    pub api_ms: u64,
}

/// One usage limit: how much of it is used, and when it resets.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageLimit {
    /// `Session`, `Weekly`, `Weekly · Fable`, ...
    pub label: String,
    pub percent: f64,
    /// ms since the Unix epoch.
    pub resets_at: Option<u64>,
    /// Past the warning line (`warning`, `critical`).
    pub severity: String,
}
