//! Hippocampus: one shared, poison-resistant memory per project for every
//! coding agent.
//!
//! Trust comes from where a memory's content came from, never from what it
//! says. See [`trust`] for the rules and [`hippo::Hippo`] for the single
//! write path that enforces them.

pub mod ci;
pub mod config;
pub mod gitprov;
pub mod hash;
pub mod hippo;
pub mod hooks;
pub mod index;
pub mod install;
pub mod ledger;
pub mod mcp;
pub mod model;
pub mod render;
pub mod scope;
pub mod secrets;
pub mod store;
pub mod trust;
pub mod tui;

pub use hippo::{ForgetPlan, ForgetTarget, Handoff, Hippo, RememberInput};
pub use model::{Kind, Memory, Source, SourceType, Status, Tier, Visibility};
pub use trust::Actor;
