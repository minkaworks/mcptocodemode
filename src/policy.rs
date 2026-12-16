use crate::catalog::{find_server, find_tool};
use crate::types::{SharedCatalog, ToolCall};
use std::collections::HashSet;
use std::sync::Arc;

/// A check that runs before a call goes upstream. An `Err` refuses the call.
pub type BeforeCall = Arc<dyn Fn(&ToolCall) -> Result<(), String> + Send + Sync>;

/// Refuses any method its server does not mark `readOnlyHint: true`.
/// Resources and prompts are read-only. `allow` holds `server.method` or
/// `server.*`, by ident or config name.
pub fn read_only_policy(catalog: SharedCatalog, allow: &[String]) -> BeforeCall {
    let allow: HashSet<String> = allow.iter().cloned().collect();
    Arc::new(move |call: &ToolCall| {
        let catalog = catalog.read().unwrap_or_else(|e| e.into_inner());
        let server = find_server(&catalog, &call.server);
        if let Some(server) = server
            && find_tool(server, &call.method).is_some_and(|tool| tool.read_only())
        {
            return Ok(());
        }
        let names: Vec<&str> = match server {
            Some(server) => vec![server.ident.as_str(), server.name.as_str()],
            None => vec![call.server.as_str()],
        };
        if names.iter().any(|name| allow.contains(&format!("{name}.{}", call.method)) || allow.contains(&format!("{name}.*"))) {
            return Ok(());
        }
        let target = format!("{}.{}", server.map(|s| s.ident.as_str()).unwrap_or(call.server.as_str()), call.method);
        Err(format!(
            "{target} is not marked read-only by its server, and this mcptocodemode runs with --read-only. Start it with --allow {target} to permit it."
        ))
    })
}
