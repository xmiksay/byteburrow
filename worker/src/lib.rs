//! `byteburrow-worker` (ADR 0010): the stateless processing worker, and —
//! with only the light `api` feature — the worker contract and the EXIF
//! extraction that core shares with it. Core depends on this crate with
//! `default-features = false, features = ["api"]`, so none of the client
//! dependencies (WebSocket, HTTP client, TLS) reach the core binary.

#[cfg(feature = "api")]
pub mod api;
#[cfg(feature = "api")]
pub mod exif;
#[cfg(feature = "api")]
pub mod media;

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
pub mod config;
#[cfg(feature = "client")]
pub mod http;
#[cfg(feature = "client")]
pub mod llm;
#[cfg(feature = "client")]
pub mod ops;
