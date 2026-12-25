use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use crate::{Result, call::decode_value};

/// A snapshot of the privileges `TrueNAS` reported during login.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Session {
    /// The username reported by the server.
    pub username: String,
    /// The expanded role names assigned to the session.
    pub roles: BTreeSet<String>,
    allowlist: Vec<Grant>,
}

#[derive(Clone, Debug, Deserialize)]
struct Grant {
    method: String,
    resource: String,
}

#[derive(Deserialize)]
struct Login {
    user_info: UserInfo,
}

#[derive(Deserialize)]
struct UserInfo {
    pw_name: String,
    privilege: Privilege,
}

#[derive(Deserialize)]
struct Privilege {
    roles: RoleSet,
    allowlist: Vec<Grant>,
}

#[derive(Deserialize)]
struct RoleSet {
    #[serde(rename = "$set")]
    values: BTreeSet<String>,
}

impl Session {
    pub(crate) fn from_login(result: &Value) -> Result<Self> {
        let user = decode_value::<Login>(result)?.user_info;
        Ok(Self {
            username: user.pw_name,
            roles: user.privilege.roles.values,
            allowlist: user.privilege.allowlist,
        })
    }

    /// Whether the login reports the full administrator role.
    pub fn is_full_admin(&self) -> bool {
        self.roles.contains("FULL_ADMIN")
    }

    /// Whether the login's allowlist grants a call to this method.
    pub fn may_call(&self, method: &str) -> bool {
        self.allows("CALL", method)
    }

    /// Whether the login's allowlist grants a subscription to this event name.
    pub fn may_subscribe(&self, name: &str) -> bool {
        self.allows("SUBSCRIBE", name)
    }

    fn allows(&self, action: &str, resource: &str) -> bool {
        self.allowlist.iter().any(|grant| {
            (grant.method == "*" || grant.method == action)
                && (grant.resource == "*" || grant.resource == resource)
        })
    }
}
