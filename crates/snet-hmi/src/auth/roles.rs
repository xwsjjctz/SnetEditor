//! The fixed role table (design doc §4). Custom roles are not supported in this phase.

use crate::core::{ApiError, Capability};
use std::collections::BTreeSet;

pub const ROLE_NAMES: &[&str] = &[
    "viewer",
    "operator",
    "engineer",
    "sysadmin",
    "useradmin",
    "auditor",
];

use Capability::*;

const VIEWER: &[Capability] = &[View];
const OPERATOR: &[Capability] = &[View, PictureOperate, Setpoint, Drive, AlarmAck, AlarmShelve];
const ENGINEER: &[Capability] = &[
    Engineering,
    View,
    PictureOperate,
    Setpoint,
    Drive,
    AlarmAck,
    AlarmShelve,
    PointWrite,
    AlarmSuppress,
    AuditRead,
];
const SYSADMIN: &[Capability] = &[
    Engineering,
    View,
    PictureOperate,
    Setpoint,
    Drive,
    AlarmAck,
    AlarmShelve,
    PointWrite,
    AlarmSuppress,
    AuditRead,
    PointForce,
];
const USERADMIN: &[Capability] = &[View, UserAdmin, AuditRead];
const AUDITOR: &[Capability] = &[View, AuditRead];

pub fn role_capabilities(role: &str) -> Option<&'static [Capability]> {
    Some(match role {
        "viewer" => VIEWER,
        "operator" => OPERATOR,
        "engineer" => ENGINEER,
        "sysadmin" => SYSADMIN,
        "useradmin" => USERADMIN,
        "auditor" => AUDITOR,
        _ => return None,
    })
}

/// Union of the capabilities of the given roles (unknown names contribute nothing).
pub fn capabilities_of(roles: &[String]) -> BTreeSet<Capability> {
    roles
        .iter()
        .filter_map(|role| role_capabilities(role))
        .flat_map(|caps| caps.iter().copied())
        .collect()
}

/// Validate, lower-case, de-duplicate and order a requested role list. At least one role.
pub fn normalize_roles(input: &[String]) -> Result<Vec<String>, ApiError> {
    let mut wanted = BTreeSet::new();
    for role in input {
        let role = role.trim().to_lowercase();
        if role_capabilities(&role).is_none() {
            return Err(ApiError::bad_request(format!(
                "unknown role '{}'; valid roles: {}",
                role.chars().take(32).collect::<String>(),
                ROLE_NAMES.join(", ")
            )));
        }
        wanted.insert(role);
    }
    if wanted.is_empty() {
        return Err(ApiError::bad_request("at least one role is required"));
    }
    Ok(ROLE_NAMES
        .iter()
        .filter(|name| wanted.contains(**name))
        .map(|name| (*name).to_owned())
        .collect())
}

/// Roles as stored in `hmi_user.roles` (comma separated, canonical order).
pub fn parse_stored(roles: &str) -> Vec<String> {
    roles
        .split(',')
        .map(str::trim)
        .filter(|role| role_capabilities(role).is_some())
        .map(str::to_owned)
        .collect()
}

pub fn encode_stored(roles: &[String]) -> String {
    roles.join(",")
}

pub fn capability_names(capabilities: &BTreeSet<Capability>) -> Vec<String> {
    capabilities
        .iter()
        .filter_map(|cap| {
            serde_json::to_value(cap)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn useradmin_has_no_process_rights() {
        let caps = capabilities_of(&["useradmin".to_owned()]);
        assert!(caps.contains(&UserAdmin));
        assert!(!caps.contains(&Setpoint));
        assert!(!caps.contains(&PointWrite));
    }

    #[test]
    fn sysadmin_adds_force_only_over_engineer() {
        let eng = capabilities_of(&["engineer".to_owned()]);
        let sys = capabilities_of(&["sysadmin".to_owned()]);
        assert!(!eng.contains(&PointForce));
        assert!(sys.contains(&PointForce));
        assert!(eng.is_subset(&sys));
        assert!(!sys.contains(&UserAdmin));
    }

    #[test]
    fn normalize_orders_and_dedups() {
        let roles =
            normalize_roles(&["Useradmin".into(), "sysadmin".into(), "sysadmin".into()]).unwrap();
        assert_eq!(roles, vec!["sysadmin", "useradmin"]);
        assert!(normalize_roles(&[]).is_err());
        assert!(normalize_roles(&["root".into()]).is_err());
    }
}
