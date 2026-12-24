// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Shared code of the ghvisualize desktop app and the `ghvisualize-agent`
//! command line tool: GitHub and git access, the data model, diff parsing,
//! and the review drafts an agent writes for the app.

pub mod agent;
pub mod backend;
pub mod claude_limits;
pub mod config;
pub mod conversation;
pub mod diff;
pub mod dropbox;
pub mod instance_key;
pub mod merge;
pub mod model;
pub mod pairing;
pub mod phone_drafts;
pub mod phone_sync;
pub mod presence;
pub mod question;
pub mod repo_status;
pub mod review;
pub mod sealed;
pub mod stack;
