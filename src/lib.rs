//! Shared code of the ghvisualize desktop app and the `ghvisualize-agent`
//! command line tool: GitHub and git access, the data model, diff parsing,
//! and the review drafts an agent writes for the app.

pub mod agent;
pub mod backend;
pub mod config;
pub mod conversation;
pub mod diff;
pub mod merge;
pub mod model;
pub mod question;
pub mod review;
pub mod stack;
