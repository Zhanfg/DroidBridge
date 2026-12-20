//! The root edition's MCP ingress: the loopback listener runs in this daemon from the settings
//! it owns, and serves the Runtime host while one is active. The frontend changes the settings
//! only through the operations here, each of which commits before it applies and answers with the
//! committed state.

use crate::settings::SettingsStore;
use runtime::{McpFacade, McpHost, McpListener};
use serde_json::{Value, json};

const LISTENER_FAILED: &str = "MCP_LISTENER_FAILED";
const RUNTIME_UNAVAILABLE: &str = "RUNTIME_UNAVAILABLE";

pub(crate) struct DaemonIngress<H> {
    settings: SettingsStore,
    port: u16,
    product_version: String,
    host: Option<H>,
    listener: Option<(McpListener, Option<String>)>,
    listener_failed: bool,
}

impl<H: McpHost + Clone + 'static> DaemonIngress<H> {
    pub(crate) fn new(settings: SettingsStore, port: u16) -> Self {
        Self {
            settings,
            port,
            product_version: env!("CARGO_PKG_VERSION").to_owned(),
            host: None,
            listener: None,
            listener_failed: false,
        }
    }

    /// Serves [host], or nothing while it is none; both stop what served the previous host.
    pub(crate) fn attach(&mut self, host: Option<H>) {
        self.stop_listener();
        self.host = host;
        self.reconcile();
    }

    /// Brings the loopback listener to the committed settings.
    pub(crate) fn reconcile(&mut self) {
        self.reconcile_listener();
    }

    pub(crate) fn mcp_settings(&mut self) -> Value {
        match self.settings.mcp() {
            Ok(settings) => self.mcp_status(settings.enabled),
            Err(_) => failure("IO_ERROR"),
        }
    }

    pub(crate) fn mcp_set_enabled(&mut self, enabled: bool) -> Value {
        let Ok(mut settings) = self.settings.mcp() else {
            return failure("IO_ERROR");
        };
        if settings.enabled != enabled {
            settings.enabled = enabled;
            if self.settings.commit_mcp(&settings).is_err() {
                return failure("IO_ERROR");
            }
        }
        self.reconcile_listener();
        self.mcp_status(enabled)
    }

    pub(crate) fn mcp_rotate(&mut self) -> Value {
        let Ok(mut settings) = self.settings.mcp() else {
            return failure("IO_ERROR");
        };
        let Ok(token) = crate::settings::new_token() else {
            return failure("IO_ERROR");
        };
        settings.token = token;
        if self.settings.commit_mcp(&settings).is_err() {
            return failure("IO_ERROR");
        }
        self.reconcile_listener();
        self.mcp_status(settings.enabled)
    }

    pub(crate) fn mcp_reveal(&self) -> Value {
        match self.settings.mcp() {
            Ok(settings) => json!({"schema_version": 1, "token": settings.token}),
            Err(_) => failure("IO_ERROR"),
        }
    }

    fn mcp_status(&self, enabled: bool) -> Value {
        let running = enabled
            && self
                .listener
                .as_ref()
                .is_some_and(|(listener, _)| listener.local_state() == "running");
        let reason = if !enabled || running {
            None
        } else if self.host.is_none() {
            Some(RUNTIME_UNAVAILABLE)
        } else if self.listener_failed || self.listener.is_some() {
            Some(LISTENER_FAILED)
        } else {
            None
        };
        let state = match (reason, running) {
            (Some(_), _) => "failed",
            (None, true) => "running",
            (None, false) => "stopped",
        };
        let mut status = json!({
            "schema_version": 1,
            "enabled": enabled,
            "listener": state,
            "endpoint": format!("http://127.0.0.1:{}/mcp", self.port),
            "protocol_version": runtime::MCP_PROTOCOL_VERSION,
        });
        if let Some(reason) = reason {
            status["reason"] = Value::from(reason);
        }
        status
    }

    /// Keeps the loopback HTTP listener alive while Local MCP is enabled.
    fn reconcile_listener(&mut self) {
        let token = self
            .settings
            .mcp()
            .ok()
            .filter(|settings| settings.enabled)
            .map(|settings| settings.token);
        let Some(host) = self.host.clone() else {
            self.stop_listener();
            return;
        };
        let Some(token) = token else {
            self.stop_listener();
            return;
        };
        if let Some((listener, current)) = &mut self.listener {
            if listener.state() == "running" {
                if *current == Some(token.clone()) {
                    return;
                }
                if listener.set_token(Some(token.clone())).is_ok() {
                    *current = Some(token);
                    return;
                }
                self.stop_listener();
                self.listener_failed = true;
                return;
            }
            self.stop_listener();
        }
        let started = McpFacade::new(host, self.product_version.clone())
            .and_then(|facade| McpListener::start(self.port, Some(token.clone()), facade));
        match started {
            Ok(listener) => {
                self.listener = Some((listener, Some(token)));
                self.listener_failed = false;
            }
            Err(_) => self.listener_failed = true,
        }
    }

    fn stop_listener(&mut self) {
        if let Some((listener, _)) = self.listener.take() {
            listener.stop();
        }
        self.listener_failed = false;
    }
}

impl<H> Drop for DaemonIngress<H> {
    fn drop(&mut self) {
        if let Some((listener, _)) = self.listener.take() {
            listener.stop();
        }
    }
}

fn failure(code: &str) -> Value {
    json!({"schema_version": 1, "error": code})
}
