//! Routes, view state and wording. Nothing here depends on GPUI, so it can be
//! tested, and reused, without a window.

#[path = "../access/model/account.rs"]
pub mod account;
#[path = "../storage/model/databases.rs"]
pub mod databases;
pub mod errors;
pub mod format;
pub mod forms;
pub mod history;
pub mod live;
pub mod palette;
pub mod route;
pub mod session;
pub mod specs;
pub mod text;
