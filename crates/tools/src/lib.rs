//! What the server and both clients share about tools: the shape of each tool's details, and how clients render its calls and results.
//!
//! Renderers are kept apart from the tools the server can call, and looked up by the name a call gives, so a tool that's removed from the server keeps its renderer for the sessions that called it.
//! A call to a tool with no renderer here, such as one newer than the client, gets the [generic](render) one, as do details that don't read as their tool's.

pub mod details;
mod render;
pub mod styled;

pub use render::{State, render, shows};
