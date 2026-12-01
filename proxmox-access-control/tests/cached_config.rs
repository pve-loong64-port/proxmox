#![cfg(feature = "impl")]

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use anyhow::Error;
use nix::unistd::{Uid, User};
use serde_json::json;

use proxmox_access_control::CachedUserInfo;
use proxmox_access_control::acl::{self, AclTree};
use proxmox_access_control::init::{AccessControlConfig, init};
use proxmox_access_control::user;
use proxmox_section_config::SectionConfigData;

struct TestConfig {
    roles: HashMap<&'static str, (u64, &'static str)>,
    privileges: HashMap<&'static str, u64>,
    generation: AtomicUsize,
}

impl AccessControlConfig for TestConfig {
    fn privileges(&self) -> &HashMap<&str, u64> {
        &self.privileges
    }

    fn roles(&self) -> &HashMap<&str, (u64, &str)> {
        &self.roles
    }

    fn cache_generation(&self) -> Option<usize> {
        Some(self.generation.load(Ordering::SeqCst))
    }

    fn increment_cache_generation(&self) -> Result<(), Error> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn init_user_config(&self, config: &mut SectionConfigData) -> Result<(), Error> {
        config
            .sections
            .entry("root@pam".into())
            .or_insert_with(|| ("user".into(), json!({"userid": "root@pam", "enable": true})));
        Ok(())
    }
}

fn set_mtime(path: &Path, mtime: SystemTime) -> Result<(), Error> {
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(mtime)?;
    assert_eq!(fs::metadata(path)?.modified()?, mtime);
    Ok(())
}

#[test]
fn cached_acl_and_user_config_reload_with_same_mtime() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let current = User::from_uid(Uid::current())?.unwrap();
    proxmox_product_config::init(current.clone(), current);
    let config: &'static TestConfig = Box::leak(Box::new(TestConfig {
        roles: HashMap::from([("Audit", (2, ""))]),
        privileges: HashMap::from([("Audit", 2)]),
        generation: AtomicUsize::new(1),
    }));
    init(config, dir.path())?;

    let acl_path = dir.path().join("acl.cfg");
    let user_path = dir.path().join("user.cfg");
    let alice = "alice@test".parse()?;

    // ACL cache: save grant, replace with empty at the exact same mtime, remove, and restore.
    let grant = AclTree::from_raw("acl:1:/object:alice@test:Audit")?;
    acl::save_config(&grant)?;
    let acl_mtime = fs::metadata(&acl_path)?.modified()?;
    assert_eq!(acl::cached_config()?.lookup_privs(&alice, &["object"]), 2);
    assert_eq!(CachedUserInfo::new()?.lookup_privs(&alice, &["object"]), 2);

    acl::save_config(&AclTree::new())?;
    set_mtime(&acl_path, acl_mtime)?;
    assert_eq!(acl::cached_config()?.lookup_privs(&alice, &["object"]), 0);
    assert_eq!(CachedUserInfo::new()?.lookup_privs(&alice, &["object"]), 0);

    acl::save_config(&grant)?;
    set_mtime(&acl_path, acl_mtime)?;
    assert_eq!(acl::cached_config()?.lookup_privs(&alice, &["object"]), 2);

    fs::remove_file(&acl_path)?;
    assert_eq!(acl::cached_config()?.lookup_privs(&alice, &["object"]), 0);

    acl::save_config(&grant)?;
    set_mtime(&acl_path, acl_mtime)?;
    assert_eq!(acl::cached_config()?.lookup_privs(&alice, &["object"]), 2);

    // User cache: save active user, disable at the exact same mtime, remove, and restore.
    let (mut users, _) = user::config()?;
    users.sections.insert(
        "alice@test".into(),
        (
            "user".into(),
            json!({"userid": "alice@test", "enable": true}),
        ),
    );
    user::save_config(&users)?;
    let user_mtime = fs::metadata(&user_path)?.modified()?;
    assert!(CachedUserInfo::new()?.is_active_auth_id(&alice));

    users.sections.insert(
        "alice@test".into(),
        (
            "user".into(),
            json!({"userid": "alice@test", "enable": false}),
        ),
    );
    user::save_config(&users)?;
    set_mtime(&user_path, user_mtime)?;
    assert!(!CachedUserInfo::new()?.is_active_auth_id(&alice));

    users.sections.insert(
        "alice@test".into(),
        (
            "user".into(),
            json!({"userid": "alice@test", "enable": true}),
        ),
    );
    user::save_config(&users)?;
    set_mtime(&user_path, user_mtime)?;
    assert!(CachedUserInfo::new()?.is_active_auth_id(&alice));

    fs::remove_file(&user_path)?;
    let missing_users = user::cached_config()?;
    assert!(!missing_users.sections.contains_key("alice@test"));
    assert!(missing_users.sections.contains_key("root@pam"));

    user::save_config(&users)?;
    set_mtime(&user_path, user_mtime)?;
    assert!(CachedUserInfo::new()?.is_active_auth_id(&alice));

    Ok(())
}
