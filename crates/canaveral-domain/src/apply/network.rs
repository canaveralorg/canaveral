//! Network inside apply: ingress and hostname handlers. The project network
//! record adapter stays in `project_network` beside them.

use super::*;

pub(in crate::apply) mod hostname;
pub(in crate::apply) mod ingress;
