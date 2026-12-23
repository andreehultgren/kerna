use rand::RngExt;
use sha2::{Digest, Sha256};

use crate::models::{Memory, Role, Sensitivity, SourcePermissions, User};

/// Generate a new bearer API token (`krn_<48 hex chars>`), returning `(raw_token, sha256_hex, prefix)`.
pub fn generate_api_token() -> (String, String, String) {
    let mut bytes = [0u8; 24];
    rand::rng().fill(&mut bytes);
    let raw = format!("krn_{}", hex::encode(bytes));
    let hash = hash_token(&raw);
    let prefix = raw[..12].to_string();
    (raw, hash, prefix)
}

/// Generate a one-time onboarding invite token (`inv_<48 hex chars>`), returning `(raw, sha256_hex)`.
pub fn generate_invite_token() -> (String, String) {
    let mut bytes = [0u8; 24];
    rand::rng().fill(&mut bytes);
    let raw = format!("inv_{}", hex::encode(bytes));
    let hash = hash_token(&raw);
    (raw, hash)
}

/// Hash an existing token deterministically (SHA-256 hex).
pub fn hash_token(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

const PBKDF2_ITERATIONS: u32 = 100_000;

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut block_key = [0u8; 64];
    if key.len() > 64 {
        let mut h = Sha256::new();
        h.update(key);
        let digest = h.finalize();
        block_key[..32].copy_from_slice(&digest);
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= block_key[i];
        opad[i] ^= block_key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &salt_block);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

/// Hash a user password using salted PBKDF2-HMAC-SHA256 (`pbkdf2_sha256$100000$<salt_hex>$<dk_hex>`).
pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::rng().fill(&mut salt);
    let dk = pbkdf2_hmac_sha256(password.as_bytes(), &salt, PBKDF2_ITERATIONS);
    format!(
        "pbkdf2_sha256${}${}${}",
        PBKDF2_ITERATIONS,
        hex::encode(salt),
        hex::encode(dk)
    )
}

/// Constant-time password verification against a stored `pbkdf2_sha256$...` hash.
pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2_sha256" {
        return false;
    }
    let Ok(iters) = parts[1].parse::<u32>() else {
        return false;
    };
    let (Ok(salt), Ok(expected)) = (hex::decode(parts[2]), hex::decode(parts[3])) else {
        return false;
    };
    if expected.len() != 32 || iters == 0 || iters > 1_000_000 {
        return false;
    }
    let actual = pbkdf2_hmac_sha256(password.as_bytes(), &salt, iters);
    let mut diff = 0u8;
    for (a, b) in actual.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Enforce source permissions when a user (or their AI agent) attempts to read a shared-brain memory.
///
/// Rules:
/// 1. `Restricted` memories are NEVER readable by `Role::Intern`, even if teams overlap.
/// 2. Original author (`created_by_id`) and explicitly listed `allowed_users` can always read their own promoted memory.
/// 3. `Role::Admin` can read `Public` and `Team` memories; for `Restricted` memories, `Admin` can read unless `allowed_roles` or `allowed_users` explicitly excludes them (Wait: if `allowed_teams` is set on `Restricted`, even an Admin outside that team is blocked unless they are in `allowed_teams` or `allowed_users` — prevents accidental HR/board leaks!).
/// 4. If `allowed_roles` is non-empty, the caller's role must be listed.
/// 5. For `Public` sensitivity: readable by everyone in the org (unless `allowed_teams` or `allowed_roles` narrows it).
/// 6. For `Team` sensitivity: if `allowed_teams` is non-empty, caller must share at least one team (case-insensitive); if `allowed_teams` is empty, readable by non-intern org members (or listed roles/users).
/// 7. For `Restricted` sensitivity: caller must NOT be `Intern`, AND must match `allowed_teams` (if non-empty) OR `allowed_users` (if explicitly listed) OR `allowed_roles` (when teams empty).
pub fn can_read_shared_memory(user: &User, memory: &Memory) -> bool {
    can_read_permissions(user, &memory.permissions, &memory.provenance.created_by_id)
}

pub fn can_read_permissions(
    user: &User,
    perms: &SourcePermissions,
    created_by_id: &str,
) -> bool {
    // Author or explicitly allowed user always has access
    if user.id == created_by_id || perms.allowed_users.iter().any(|id| id == &user.id) {
        return true;
    }

    // Hard floor: interns can never read Restricted material
    if perms.sensitivity == Sensitivity::Restricted && user.role == Role::Intern {
        return false;
    }

    // Explicit role allowlist
    if !perms.allowed_roles.is_empty() && !perms.allowed_roles.contains(&user.role) {
        return false;
    }

    let shares_team = !perms.allowed_teams.is_empty()
        && perms.allowed_teams.iter().any(|allowed| {
            user.teams
                .iter()
                .any(|t| t.eq_ignore_ascii_case(allowed.trim()))
        });

    match perms.sensitivity {
        Sensitivity::Public => {
            if perms.allowed_teams.is_empty() {
                true
            } else {
                shares_team || user.role == Role::Admin
            }
        }
        Sensitivity::Team => {
            if perms.allowed_teams.is_empty() {
                // Team-scoped with no specific team listed: visible to regular members/gardeners/admins, not interns
                user.role != Role::Intern
            } else {
                shares_team || user.role == Role::Admin
            }
        }
        Sensitivity::Restricted => {
            // Strictest mode: must explicitly match allowed_teams (if specified), or allowed_roles (if teams empty).
            // Even admins outside an HR/board team cannot accidentally pull Restricted memories into their agent context
            // unless they belong to that team or are listed in allowed_roles/allowed_users.
            if !perms.allowed_teams.is_empty() {
                shares_team
            } else if !perms.allowed_roles.is_empty() {
                perms.allowed_roles.contains(&user.role)
            } else {
                user.role == Role::Admin
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn make_user(id: &str, role: Role, teams: &[&str]) -> User {
        User {
            id: id.into(),
            org_id: "org1".into(),
            email: format!("{id}@acme.se"),
            name: id.into(),
            role,
            teams: teams.iter().map(|s| s.to_string()).collect(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn intern_cannot_read_hr_restricted_memory() {
        let intern = make_user("u_intern", Role::Intern, &["engineering", "hr"]);
        let hr_member = make_user("u_hr", Role::Member, &["hr"]);
        let eng_admin = make_user("u_admin", Role::Admin, &["engineering"]);

        let perms = SourcePermissions {
            sensitivity: Sensitivity::Restricted,
            allowed_teams: vec!["hr".into()],
            allowed_roles: vec![],
            allowed_users: vec![],
            origin_source: "hr-notes".into(),
        };

        assert!(!can_read_permissions(&intern, &perms, "u_ceo"));
        assert!(can_read_permissions(&hr_member, &perms, "u_ceo"));
        assert!(!can_read_permissions(&eng_admin, &perms, "u_ceo"));
    }

    #[test]
    fn team_memory_isolated_to_team() {
        let sales = make_user("u_sales", Role::Member, &["sales"]);
        let eng = make_user("u_eng", Role::Member, &["engineering"]);
        let perms = SourcePermissions {
            sensitivity: Sensitivity::Team,
            allowed_teams: vec!["sales".into()],
            allowed_roles: vec![],
            allowed_users: vec![],
            origin_source: "slack:#sales".into(),
        };
        assert!(can_read_permissions(&sales, &perms, "u_other"));
        assert!(!can_read_permissions(&eng, &perms, "u_other"));
    }

    #[test]
    fn public_memory_readable_by_all() {
        let intern = make_user("u_intern", Role::Intern, &["engineering"]);
        let perms = SourcePermissions {
            sensitivity: Sensitivity::Public,
            allowed_teams: vec![],
            allowed_roles: vec![],
            allowed_users: vec![],
            origin_source: "handbook".into(),
        };
        assert!(can_read_permissions(&intern, &perms, "u_ceo"));
    }

    #[test]
    fn password_hash_and_verify_roundtrip() {
        let h = hash_password("correct-horse-battery-staple");
        assert!(verify_password("correct-horse-battery-staple", &h));
        assert!(!verify_password("wrong-password", &h));
    }
}
