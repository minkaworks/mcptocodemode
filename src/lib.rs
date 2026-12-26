//! MCPtoCodeMode: every MCP server behind three tools (`search`, `describe`,
//! `execute`) and a QuickJS sandbox. See SPEC.md for the contract.

pub mod agents;
pub mod blobs;
pub mod cache;
pub mod catalog;
pub mod codemode;
pub mod collate;
pub mod config;
pub mod demo;
pub mod describe;
pub mod discover;
pub mod doctor;
pub mod error;
pub mod fixtures;
pub mod ident;
pub mod install;
pub mod jsstr;
pub mod mcp;
pub mod oauth;
pub mod policy;
pub mod registry;
pub mod sandbox;
pub mod schema;
pub mod search;
pub mod server;
pub mod setup;
pub mod types;
pub mod ui;
pub mod upstream;

/// Package version, as `--version` prints it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A boxed, sendable future.
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Install the TLS crypto provider once and reuse a shared HTTP client pool.
pub fn http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            // ring keeps the build free of a C toolchain on every target. It has no
            // post-quantum key exchange, which MCP endpoints do not require.
            #[allow(deprecated)]
            let _ = rustls::crypto::ring::default_provider().install_default();
            reqwest::Client::builder().user_agent(concat!("mcptocodemode/", env!("CARGO_PKG_VERSION"))).build().expect("HTTP client")
        })
        .clone()
}
