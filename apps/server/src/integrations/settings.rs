//! What the operator configured for each live adapter. Plain data, kept
//! apart from the adapters themselves so that reading the configuration needs
//! no network client.

#[derive(Clone)]
pub struct CedarAgentConfig {
    pub base_url: String,
    pub token: Option<String>,
    /// Upload AEGIS' synthetic policies and entities on connect.
    pub sync: bool,
}

impl std::fmt::Debug for CedarAgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("CedarAgentConfig")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("sync", &self.sync)
            .finish()
    }
}

/// Integration settings read from the environment.
#[derive(Debug, Clone, Default)]
pub struct IntegrationConfig {
    pub cedar_agent: Option<CedarAgentConfig>,
    pub allowed_hosts: Vec<String>,
}
