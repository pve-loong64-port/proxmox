//! Generated API types.

// This file contains the support code for the generated API types.

use std::collections::HashMap;

use anyhow::{Error, bail, format_err};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use proxmox_schema::{ApiStringFormat, ApiType, Schema, StringSchema, api, const_regex};

mod macros;
pub(crate) use macros::__DIGIT_SPACE;
pub(crate) use macros::__fill_names;
pub(crate) use macros::__fill_properties;
use macros::generate_array_field;

pub mod array;
pub mod stringlist;
pub mod verifiers;

use proxmox_fixed_string::FixedString;

pub use proxmox_apt_api_types::APTRepositoriesResult;
pub use proxmox_apt_history::{HistoryEntry, TransactionChangelog};
pub use proxmox_deb_changelog::ChangelogEntry;

include!("../generated/types.rs");

/// A PVE Upid, contrary to a PBS Upid, contains no 'task-id' number, and Proxmox VE writes its worker ID
/// as is, without the systemd escaping of a PBS Upid.
pub struct PveUpid {
    /// The Unix PID
    pub pid: i32, // really libc::pid_t, but we don't want this as a dependency for proxmox-schema
    /// The Unix process start time from `/proc/pid/stat`
    pub pstart: u64,
    /// The task start time (Epoch)
    pub starttime: i64,
    /// Worker type (arbitrary ASCII string)
    pub worker_type: String,
    /// Worker ID (arbitrary ASCII string)
    pub worker_id: Option<String>,
    /// The authenticated entity who started the task
    pub auth_id: String,
    /// The node name.
    pub node: String,
}

const_regex! {
    pub PROXMOX_UPID_REGEX = concat!(
        r"^UPID:(?P<node>[a-zA-Z0-9]([a-zA-Z0-9\-]*[a-zA-Z0-9])?):(?P<pid>[0-9A-Fa-f]{8}):",
        r"(?P<pstart>[0-9A-Fa-f]{8,9}):(?P<starttime>[0-9A-Fa-f]{8}):",
        r"(?P<wtype>[^:\s]+):(?P<wid>[^:\s]*):(?P<authid>[^:\s]+):$"
    );
}

pub const PROXMOX_UPID_FORMAT: ApiStringFormat = ApiStringFormat::Pattern(&PROXMOX_UPID_REGEX);

pub const UPID_SCHEMA: Schema = StringSchema::new("Unique Process/Task Identifier")
    .min_length("UPID:N:12345678:12345678:12345678:::".len())
    .format(&PROXMOX_UPID_FORMAT)
    .schema();

impl ApiType for PveUpid {
    const API_SCHEMA: Schema = UPID_SCHEMA;
}

impl std::str::FromStr for PveUpid {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(cap) = PROXMOX_UPID_REGEX.captures(s) {
            let worker_id = (!cap["wid"].is_empty()).then(|| cap["wid"].to_string());

            let number_error = |err| format_err!("unable to parse UPID '{s}' - {err}");

            Ok(PveUpid {
                pid: i32::from_str_radix(&cap["pid"], 16).map_err(number_error)?,
                pstart: u64::from_str_radix(&cap["pstart"], 16).map_err(number_error)?,
                starttime: i64::from_str_radix(&cap["starttime"], 16).map_err(number_error)?,
                worker_type: cap["wtype"].to_string(),
                worker_id,
                auth_id: cap["authid"].to_string(),
                node: cap["node"].to_string(),
            })
        } else {
            bail!("unable to parse UPID '{}'", s);
        }
    }
}

impl std::fmt::Display for PveUpid {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let wid = self.worker_id.as_deref().unwrap_or_default();

        // Note: pstart can be > 32bit if uptime > 497 days, so this can result in
        // more that 8 characters for pstart

        write!(
            f,
            "UPID:{}:{:08X}:{:08X}:{:08X}:{}:{}:{}:",
            self.node, self.pid, self.pstart, self.starttime, self.worker_type, wid, self.auth_id
        )
    }
}

impl serde::Serialize for PveUpid {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        serializer.serialize_str(&ToString::to_string(self))
    }
}

impl<'de> serde::Deserialize<'de> for PveUpid {
    fn deserialize<D>(deserializer: D) -> Result<PveUpid, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ForwardToStrVisitor;

        impl serde::de::Visitor<'_> for ForwardToStrVisitor {
            type Value = PveUpid;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a valid PVE UPID")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<PveUpid, E> {
                v.parse::<PveUpid>().map_err(|_| {
                    serde::de::Error::invalid_value(serde::de::Unexpected::Str(v), &self)
                })
            }
        }

        deserializer.deserialize_str(ForwardToStrVisitor)
    }
}

/// A VMID as returned by PVE endpoints such as `/cluster/nextid`.
///
/// PVE serializes integer return values as JSON strings on older releases, so this deserializes
/// tolerantly from either a JSON number or its string form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct VmId(pub u32);

impl From<VmId> for u32 {
    fn from(id: VmId) -> u32 {
        id.0
    }
}

impl From<u32> for VmId {
    fn from(id: u32) -> Self {
        Self(id)
    }
}

impl std::fmt::Display for VmId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

impl serde::Serialize for VmId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for VmId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let id: u32 = proxmox_serde::perl::deserialize_u32(deserializer)?;
        Ok(VmId(id))
    }
}

/// Like [`proxmox_serde::perl::deserialize_bool`], but also accepts an empty string as false.
///
/// Perl's false becomes an empty string when PVE encodes a computed value as JSON, for example the
/// `enabled` flag of a disabled job from the legacy `vzdump.cron`.
fn deserialize_bool_or_empty<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: proxmox_serde::perl::FromBool,
{
    let value = Value::deserialize(deserializer)?;
    if value.as_str() == Some("") {
        return Ok(T::from_bool(false));
    }
    proxmox_serde::perl::deserialize_bool(value).map_err(serde::de::Error::custom)
}

impl IsRunning {
    pub fn is_running(self) -> bool {
        self == IsRunning::Running
    }
}

impl TaskStatus {
    pub fn is_running(&self) -> bool {
        self.status.is_running()
    }

    pub fn finished_successfully(&self) -> Option<bool> {
        self.exitstatus.as_ref().map(|status| status == "OK")
    }
}

#[derive(Deserialize, Serialize, PartialEq, Debug, Clone)]
/// Get the virtual machine configuration with both current and pending values.
///
/// (`GET /api2/json/nodes/{node}/qemu/{vmid}/pending) -> Vec<PendingConfigValue>`
pub struct PendingConfigValue {
    /// Configuration option name.
    pub key: String,
    /// Indicates a pending delete request if present and not 0. The value 2 indicates a force-delete request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete: Option<u8>,
    /// Current value.
    pub value: Option<Value>,
    /// Pending value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Value>,
}

#[api]
#[derive(Deserialize, Serialize, PartialEq, Clone)]
/// Qemu CPU model info (GET /api2/json/nodes/{node}/capabilities/qemu/cpu
pub struct QemuCpuModel {
    /// True if this is a custom CPU model.
    #[serde(deserialize_with = "proxmox_serde::perl::deserialize_bool")]
    pub custom: bool,
    /// Name of the CPU model. Identifies it for subsequent API calls. Prefixed with 'custom-' for custom models.
    pub name: String,
    /// CPU vendor visible to the guest when this model is selected. Vendor of 'reported-model' in case of custom models.
    pub vendor: String,
}

#[cfg(test)]
mod upid {
    use super::PveUpid;

    #[test]
    fn parse() {
        let upid: PveUpid = "UPID:node1:0012ABCD:0A1B2C3D:6AFA9280:qmstart:100:root@pam:"
            .parse()
            .expect("valid UPID");
        assert_eq!(upid.pid, 0x12ABCD);
        assert_eq!(upid.worker_type, "qmstart");
        assert_eq!(upid.worker_id.as_deref(), Some("100"));
    }

    #[test]
    fn out_of_range_pid_is_an_error() {
        let res = "UPID:node1:FFFFFFFF:0A1B2C3D:6AFA9280:qmstart:100:root@pam:".parse::<PveUpid>();
        assert!(res.is_err());
    }
}

#[cfg(test)]
mod array_fields {
    use proxmox_schema::ApiType;
    use serde_json::json;

    use crate::{UpdateLxcConfig, UpdateQemuConfig};

    /// The numbered properties like `net0` or `hostpci0` are optional, so an update that leaves
    /// them out passes the parameter schema.
    #[test]
    fn indexed_properties_are_optional() {
        UpdateQemuConfig::API_SCHEMA
            .verify_json(&json!({ "memory": "512" }))
            .expect("qemu update without indexed properties");
        UpdateLxcConfig::API_SCHEMA
            .verify_json(&json!({ "hostname": "ct1" }))
            .expect("lxc update without indexed properties");
    }
}

#[cfg(test)]
mod cluster_options_wire_format {
    //! Lock in the wire shape pve-cluster's parse_datacenter_config emits for GET /cluster/options.
    //! The schema declares several fields as `type: string + format: PropertyString(...)`, but the
    //! PVE handler pre-parses them into nested objects and splits two further fields into arrays of
    //! strings before returning them. If a future generator change flips any of these fields back
    //! to `Option<String>`, the unit tests below catch it.
    use serde_json::json;

    use crate::{
        ClusterOptions, ClusterOptionsCrsHa, ClusterOptionsUserTagAccessUserAllow,
        StartQemuMigrationType,
    };

    #[test]
    fn deserializes_pre_parsed_objects_and_arrays() {
        let wire = json!({
            "allowed-tags": ["foo"],
            "crs": { "ha": "static", "ha-rebalance-on-start": 1 },
            "migration": { "type": "secure", "network": "10.0.0.0/24" },
            "next-id": { "lower": 100, "upper": 999999 },
            "tag-style": { "case-sensitive": 1 },
            "user-tag-access": {
                "user-allow": "list",
                "user-allow-list": ["prod", "staging"],
            },
            "registered-tags": ["prod", "stage", "dev"],
            // bwlimit and location are NOT pre-parsed on the wire; they stay property-strings.
            // The retyping of their siblings must not flip them.
            "bwlimit": "default=1024,migration=4096",
            "location": "country=AT,city=Vienna",
        });

        let opts: ClusterOptions =
            serde_json::from_value(wire).expect("deserialize pre-parsed wire");

        let crs = opts.crs.as_ref().expect("crs object");
        assert_eq!(crs.ha, Some(ClusterOptionsCrsHa::Static));
        assert_eq!(crs.ha_rebalance_on_start, Some(true));

        let mig = opts.migration.as_ref().expect("migration object");
        assert_eq!(mig.ty, StartQemuMigrationType::Secure);
        assert_eq!(mig.network.as_deref(), Some("10.0.0.0/24"));

        let nid = opts.next_id.as_ref().expect("next-id object");
        assert_eq!(nid.lower, Some(100));
        assert_eq!(nid.upper, Some(999999));

        let ts = opts.tag_style.as_ref().expect("tag-style object");
        assert_eq!(ts.case_sensitive, Some(true));

        let uta = opts
            .user_tag_access
            .as_ref()
            .expect("user-tag-access object");
        assert_eq!(
            uta.user_allow,
            Some(ClusterOptionsUserTagAccessUserAllow::List)
        );
        assert_eq!(
            uta.user_allow_list.as_deref(),
            Some(&["prod".to_string(), "staging".to_string()][..]),
        );

        assert_eq!(
            opts.registered_tags.as_deref(),
            Some(&["prod".to_string(), "stage".to_string(), "dev".to_string()][..]),
        );

        // Sanity: bwlimit and location stay a String even after the retype of their
        // property-string siblings.
        assert_eq!(opts.bwlimit.as_deref(), Some("default=1024,migration=4096"));
        assert_eq!(opts.location.as_deref(), Some("country=AT,city=Vienna"));
    }

    #[test]
    fn missing_and_partial_fields_deserialize() {
        // crs, registered_tags, next_id, tag_style and the rest absent; one sub-struct field set
        // partially (migration has only ty).
        let wire = json!({
            "allowed-tags": [],
            "migration": { "type": "insecure" },
            "user-tag-access": { "user-allow": "free" },
        });

        let opts: ClusterOptions = serde_json::from_value(wire).expect("deserialize partial wire");

        assert!(opts.crs.is_none());
        assert!(opts.next_id.is_none());
        assert!(opts.registered_tags.is_none());
        assert!(opts.tag_style.is_none());

        let mig = opts.migration.as_ref().expect("migration object");
        assert_eq!(mig.ty, StartQemuMigrationType::Insecure);
        assert!(mig.network.is_none());

        let uta = opts
            .user_tag_access
            .as_ref()
            .expect("user-tag-access object");
        assert_eq!(
            uta.user_allow,
            Some(ClusterOptionsUserTagAccessUserAllow::Free)
        );
        assert!(uta.user_allow_list.is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::PveUpid;

    #[test]
    fn upid_worker_id_round_trip() {
        for (upid, id) in [
            (
                "UPID:pve-a2:00339D8F:0BF2EDD7:6B05391C:cephmirrorpoint:7003,7004:root@pam!pdm:",
                Some("7003,7004"),
            ),
            (
                "UPID:pve-b1:0016A9C3:0332D97A:6B053CEC:cephmirrorrelease:vmpool,ns1:root@pam:",
                Some("vmpool,ns1"),
            ),
            (
                "UPID:pve-a1:0032E48B:07EEB4F7:6B053D02:cephmirrorjob:drlab-prod:root@pam:",
                Some("drlab-prod"),
            ),
            (
                "UPID:pve-a1:0032E48B:07EEB4F7:6B053D02:aptupdate::root@pam:",
                None,
            ),
        ] {
            let parsed: PveUpid = upid.parse().unwrap();
            assert_eq!(parsed.worker_id.as_deref(), id);
            assert_eq!(parsed.to_string(), upid);
        }
    }
}

#[cfg(test)]
mod backup_job_wire_format {
    //! Lock in the wire shape of the backup job endpoints. The fixtures are what the PVE 9 handlers
    //! return for the output of the real vzdump.cron and jobs.cfg parsers: legacy jobs carry
    //! string-encoded values and an empty string for a disabled job, jobs.cfg ones carry numbers,
    //! and both return the fleecing, performance and prune-backups options as objects.
    use serde_json::json;

    use crate::{
        BackupJob, BackupJobCompress, BackupJobGuestType, BackupJobIncludedVolumes, BackupJobMode,
        GuestNotBackedUp, GuestType,
    };

    #[test]
    fn job_list() {
        let wire = json!([
            {
                "bwlimit": "0",
                "compress": "1",
                "enabled": "1",
                "id": "06d1bebc2e887fbcb6dee829c7bbf9b418bb6866:1",
                "mode": "snapshot",
                "quiet": 1,
                "schedule": "sat 21:00",
                "storage": "local",
                "vmid": "100,101"
            },
            {
                "all": 1,
                "enabled": "",
                "exclude": "102,103",
                "id": "06d1bebc2e887fbcb6dee829c7bbf9b418bb6866:2",
                "mailnotification": "always",
                "mode": "stop",
                "prune-backups": { "keep-last": "3" },
                "schedule": "mon,tue 03:30"
            },
            {
                "bwlimit": 1000,
                "comment": "nightly",
                "compress": "0",
                "enabled": 0,
                "exclude-path": ["/tmp/*", "/var/log/*.log"],
                "fleecing": { "enabled": 1, "storage": "local-lvm" },
                "id": "backup-1a2b3c4d-0001",
                "mode": "snapshot",
                "next-run": 1794859200,
                "notes-template": "{{guestname}}",
                "notification-mode": "auto",
                "performance": { "max-workers": "4" },
                "prune-backups": { "keep-last": "3", "keep-weekly": "2" },
                "repeat-missed": 1,
                "schedule": "21:00",
                "storage": "local",
                "type": "vzdump",
                "vmid": "100,101,105"
            },
            {
                "compress": "zstd",
                "enabled": 1,
                "id": "backup-1a2b3c4d-0002",
                "mode": "stop",
                "next-run": 1795222800,
                "pbs-change-detection-mode": "metadata",
                "schedule": "sat 02:00",
                "storage": "pbs",
                "type": "vzdump",
                "vmid": "101"
            }
        ]);

        let jobs: Vec<BackupJob> = serde_json::from_value(wire).expect("deserialize job list");
        assert_eq!(jobs.len(), 4);

        assert_eq!(jobs[0].enabled, Some(true));
        assert_eq!(jobs[0].compress, Some(BackupJobCompress::LegacyLzo));
        assert_eq!(jobs[0].bwlimit, Some(0));
        assert_eq!(jobs[0].vmid.as_deref(), Some("100,101"));

        assert_eq!(jobs[1].enabled, Some(false));
        assert_eq!(jobs[1].all, Some(true));
        let prune = jobs[1]
            .prune_backups
            .as_ref()
            .expect("prune-backups object");
        assert_eq!(prune.keep_last, Some(3));

        let job = &jobs[2];
        assert_eq!(job.enabled, Some(false));
        assert_eq!(job.compress, Some(BackupJobCompress::Off));
        assert_eq!(job.bwlimit, Some(1000));
        assert_eq!(
            job.exclude_path.as_deref(),
            Some(&["/tmp/*".to_string(), "/var/log/*.log".to_string()][..]),
        );
        let fleecing = job.fleecing.as_ref().expect("fleecing object");
        assert_eq!(fleecing.enabled, Some(true));
        assert_eq!(fleecing.storage.as_deref(), Some("local-lvm"));
        let performance = job.performance.as_ref().expect("performance object");
        assert_eq!(performance.max_workers, Some(4));
        let prune = job.prune_backups.as_ref().expect("prune-backups object");
        assert_eq!((prune.keep_last, prune.keep_weekly), (Some(3), Some(2)));
        assert_eq!(job.next_run, Some(1794859200));

        assert_eq!(jobs[3].enabled, Some(true));
        assert_eq!(jobs[3].mode, Some(BackupJobMode::Stop));
    }

    #[test]
    fn legacy_job_from_pve8() {
        // PVE 8 keeps the parser's starttime and dow next to the schedule it derives from them.
        let wire = json!({
            "all": 1,
            "dow": "mon,tue",
            "enabled": "",
            "exclude": "102,103",
            "id": "06d1bebc2e887fbcb6dee829c7bbf9b418bb6866:2",
            "mode": "stop",
            "schedule": "mon,tue 03:30",
            "starttime": "03:30"
        });

        let job: BackupJob = serde_json::from_value(wire).expect("deserialize legacy job");
        assert_eq!(job.enabled, Some(false));
        assert_eq!(job.schedule.as_deref(), Some("mon,tue 03:30"));

        let wire = json!({ "id": "backup-1a2b3c4d-0001", "enabled": "maybe" });
        assert!(serde_json::from_value::<BackupJob>(wire).is_err());
    }

    #[test]
    fn included_volumes() {
        let wire = json!({
            "children": [
                {
                    "children": [
                        {
                            "id": "100:scsi0",
                            "included": 1,
                            "leaf": 1,
                            "name": "local-lvm:vm-100-disk-0",
                            "reason": "backup=yes"
                        },
                        {
                            "id": "100:scsi1",
                            "included": 0,
                            "leaf": 1,
                            "name": "local-lvm:vm-100-disk-2",
                            "reason": "backup=no"
                        },
                        {
                            "id": "100:efidisk0",
                            "included": 0,
                            "leaf": 1,
                            "name": "local-lvm:vm-100-disk-1",
                            "reason": "efidisk but no OVMF BIOS"
                        }
                    ],
                    "id": 100,
                    "leaf": 0,
                    "name": "web",
                    "type": "qemu"
                },
                {
                    "children": [
                        {
                            "id": "101:rootfs",
                            "included": 1,
                            "leaf": 1,
                            "name": "local-lvm:vm-101-disk-0",
                            "reason": "rootfs"
                        },
                        {
                            "id": "101:mp0",
                            "included": 0,
                            "leaf": 1,
                            "name": "local-lvm:vm-101-disk-1",
                            "reason": "disabled"
                        },
                        {
                            "id": "101:mp1",
                            "included": 0,
                            "leaf": 1,
                            "name": "/srv/share",
                            "reason": "not a volume"
                        }
                    ],
                    "id": 101,
                    "leaf": 0,
                    "name": "db",
                    "type": "lxc"
                },
                { "id": 105, "leaf": 1, "type": "unknown" }
            ]
        });

        let tree: BackupJobIncludedVolumes =
            serde_json::from_value(wire).expect("deserialize included volumes");
        let guests = &tree.children;
        assert_eq!(guests.len(), 3);

        assert_eq!(
            (guests[0].id, guests[0].ty),
            (100, BackupJobGuestType::Qemu)
        );
        let volumes = guests[0].children.as_deref().expect("qemu volumes");
        let included: Vec<bool> = volumes.iter().map(|volume| volume.included).collect();
        assert_eq!(included, [true, false, false]);

        assert_eq!((guests[1].id, guests[1].ty), (101, BackupJobGuestType::Lxc));
        assert_eq!(guests[1].children.as_ref().map(Vec::len), Some(3));

        assert_eq!(
            (guests[2].id, guests[2].ty),
            (105, BackupJobGuestType::Unknown)
        );
        assert!(guests[2].name.is_none());
        assert!(guests[2].children.is_none());
    }

    #[test]
    fn not_backed_up() {
        let wire = json!([
            { "type": "qemu", "vmid": 102 },
            { "name": "cache", "type": "lxc", "vmid": 103 }
        ]);

        let guests: Vec<GuestNotBackedUp> =
            serde_json::from_value(wire).expect("deserialize guests");
        assert_eq!((guests[0].vmid, guests[0].ty), (102, GuestType::Qemu));
        assert!(guests[0].name.is_none());
        assert_eq!((guests[1].vmid, guests[1].ty), (103, GuestType::Lxc));
        assert_eq!(guests[1].name.as_deref(), Some("cache"));
    }
}

#[cfg(test)]
mod storage_config_wire_format {
    //! Lock in the wire shape of the storage index. The fixture is what the handler returns for the
    //! output of the real storage.cfg parser: the keys not declared for the index, like the path
    //! of a directory storage, are ignored.
    use serde_json::json;

    use crate::{StorageConfig, StorageContent, StorageType};

    #[test]
    fn storage_list() {
        let wire = json!([
            {
                "content": "backup,vztmpl,iso",
                "digest": "f700bf1cb7f59f9013fabce01b2b7a2bb6c493f6",
                "path": "/var/lib/vz",
                "storage": "local",
                "type": "dir"
            },
            {
                "content": "backup",
                "datastore": "store2",
                "digest": "f700bf1cb7f59f9013fabce01b2b7a2bb6c493f6",
                "disable": 1,
                "port": 8008,
                "server": "192.0.2.10",
                "shared": 1,
                "storage": "offsite",
                "type": "pbs",
                "username": "backup@pbs"
            },
            {
                "content": "backup",
                "datastore": "store1",
                "digest": "f700bf1cb7f59f9013fabce01b2b7a2bb6c493f6",
                "fingerprint": "4e:3a:12:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66",
                "namespace": "dc1/prod",
                "nodes": "n1,n2",
                "prune-backups": "keep-all=1",
                "server": "pbs.example.com",
                "shared": 1,
                "storage": "backup",
                "type": "pbs",
                "username": "pdm@pbs"
            }
        ]);

        let storages: Vec<StorageConfig> =
            serde_json::from_value(wire).expect("deserialize storage list");

        assert_eq!(storages[0].ty, StorageType::Dir);
        assert_eq!(
            storages[0].content.as_deref(),
            Some(
                &[
                    StorageContent::Backup,
                    StorageContent::Vztmpl,
                    StorageContent::Iso
                ][..]
            )
        );
        assert!(storages[0].server.is_none());

        assert_eq!(storages[1].ty, StorageType::Pbs);
        assert_eq!(storages[1].disable, Some(true));
        assert_eq!(storages[1].port, Some(8008));
        assert_eq!(storages[1].server.as_deref(), Some("192.0.2.10"));
        assert!(storages[1].namespace.is_none());
        assert!(storages[1].fingerprint.is_none());
        assert_eq!(storages[1].username.as_deref(), Some("backup@pbs"));

        assert_eq!(storages[2].datastore.as_deref(), Some("store1"));
        assert_eq!(storages[2].namespace.as_deref(), Some("dc1/prod"));
        assert_eq!(storages[2].nodes.as_deref(), Some("n1,n2"));
        assert!(storages[2].fingerprint.is_some());
        assert_eq!(storages[2].disable, None);
    }
}

#[cfg(test)]
mod cluster_task_wire_format {
    //! Lock in the wire shape of the cluster task list. The fixture is what pmxcfs holds for a node:
    //! running tasks keep their process ID, finished ones get an end time and a status instead, the
    //! internal `saved` flag is a string and tasks of API tokens have the token split off the user.
    use serde_json::json;

    use crate::ClusterTask;

    #[test]
    fn task_list() {
        let wire = json!([
            {
                "id": "100",
                "node": "pve1",
                "pid": 1234567,
                "saved": "0",
                "starttime": 1795000000,
                "type": "qmigrate",
                "upid": "UPID:pve1:0012D687:0BEBC200:6AFD86C0:qmigrate:100:root@pam:",
                "user": "root@pam"
            },
            {
                "endtime": 1794999990,
                "id": "",
                "node": "pve2",
                "saved": "1",
                "starttime": 1794999900,
                "status": "OK",
                "tokenid": "pdm",
                "type": "aptupdate",
                "upid": "UPID:pve2:00001F40:0BEBC1A0:6AFD865C:aptupdate::root@pam!pdm:",
                "user": "root@pam"
            }
        ]);

        let tasks: Vec<ClusterTask> = serde_json::from_value(wire).expect("deserialize task list");

        assert_eq!(
            (tasks[0].ty.as_str(), tasks[0].id.as_str()),
            ("qmigrate", "100")
        );
        assert_eq!(tasks[0].pid, Some(1234567));
        assert_eq!((tasks[0].endtime, tasks[0].status.as_deref()), (None, None));

        assert_eq!(tasks[1].node, "pve2");
        assert_eq!(tasks[1].pid, None);
        assert_eq!(tasks[1].endtime, Some(1794999990));
        assert_eq!(tasks[1].status.as_deref(), Some("OK"));
        assert_eq!(tasks[1].tokenid.as_deref(), Some("pdm"));
    }
}
