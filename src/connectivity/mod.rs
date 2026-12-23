//! A client for gestura.app's HTTP interface.

pub mod socket_client;

pub use socket_client::SocketClient;

use anyhow::Result;
use std::time::Duration;

/// Connection state
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}

/// Connection configuration
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ConnectionConfig {
    /// Target host for gestura.app
    pub host: String,
    /// Target port
    pub port: u16,
    /// Connection timeout
    pub timeout: Duration,
    /// Retry attempts
    pub max_retries: u32,
    /// Retry delay
    pub retry_delay: Duration,
    /// Enable mock authentication
    pub enable_auth: bool,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            host: "localhost".to_string(),
            port: 8080,
            timeout: Duration::from_secs(10),
            max_retries: 3,
            retry_delay: Duration::from_secs(2),
            enable_auth: true,
        }
    }
}

/// Trait for connection implementations
#[async_trait::async_trait]
#[allow(dead_code)]
pub trait Connection: Send + Sync {
    /// Connect to the target
    async fn connect(&mut self) -> Result<()>;

    /// Disconnect from the target
    async fn disconnect(&mut self) -> Result<()>;

    /// Send data
    async fn send(&self, data: &[u8]) -> Result<()>;

    /// Receive data (non-blocking)
    async fn receive(&mut self) -> Result<Option<Vec<u8>>>;

    /// Get connection state
    fn get_state(&self) -> ConnectionState;

    /// Check if connected
    fn is_connected(&self) -> bool {
        matches!(self.get_state(), ConnectionState::Connected)
    }
}
