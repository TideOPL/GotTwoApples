// SPDX-License-Identifier: GPL-3.0-or-later
//! On-demand live full-skeleton JSON dumper (default `Insert` / `0x2D`, active ONLY when `[debug]
//! skeleton_probe = true` or `[debug] mirror_ped = true`).
//!
//! Writes compact `<data_dir>\skeleton_dump_<model>_<n>.json` (< 2 MB) containing ALL parts
//! (`0..total_bones`: `part0` + every MetaPed clothing sub-skeleton part): bone tags, parent
//! indices, part indices, attach bones, Region A (`local-space TRS`), Region B (`obj_base`),
//! raw `invBindPose` columns + derived bind quat/pos, and model hash.

use std::path::{Path, PathBuf};

use gottwoapples_game::entity::{GameThread, read_matrix_veh};
use gottwoapples_game::mem::USER_MIN_ADDR;
use gottwoapples_game::ped::skeleton::{
    BoneDumpEntry, InvBindCols, RawTrs, SkeletonFullDump, collect_full_skeleton_dump,
    resolve_ped_skeleton_chain,
};
use gottwoapples_game::ped::{PedContext, read_ped_model_hash64};
use serde::{Deserialize, Serialize};

use crate::logger::LogHandle;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonTrs {
    pub quat: [f32; 4],
    pub pos: [f32; 3],
    pub scale: [f32; 3],
}

impl From<RawTrs> for JsonTrs {
    fn from(r: RawTrs) -> Self {
        Self {
            quat: r.quat,
            pos: r.pos,
            scale: r.scale,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonInvBind {
    pub c0: [f32; 3],
    pub c1: [f32; 3],
    pub c2: [f32; 3],
    pub c3: [f32; 3],
}

impl From<InvBindCols> for JsonInvBind {
    fn from(v: InvBindCols) -> Self {
        Self {
            c0: v.c0,
            c1: v.c1,
            c2: v.c2,
            c3: v.c3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonKnownTag {
    pub name: String,
    pub tag_hash: u32,
    pub bone_idx: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonBoneEntry {
    pub index: usize,
    pub parent: i16,
    pub slot: i16,
    #[serde(default)]
    pub part_index: u16,
    #[serde(default = "default_attach_bone")]
    pub attach_bone: i16,
    pub tag_hash: Option<u32>,
    pub tag_name: Option<String>,
    pub reg_a: Option<JsonTrs>,
    pub reg_b: Option<JsonTrs>,
    pub inv_bind: Option<JsonInvBind>,
    pub bind_quat: Option<[f32; 4]>,
    pub bind_pos: Option<[f32; 3]>,
}

fn default_attach_bone() -> i16 {
    -1
}

impl From<&BoneDumpEntry> for JsonBoneEntry {
    fn from(b: &BoneDumpEntry) -> Self {
        Self {
            index: b.index,
            parent: b.parent,
            slot: b.slot,
            part_index: b.part_index,
            attach_bone: b.attach_bone,
            tag_hash: b.tag_hash,
            tag_name: b.tag_name.map(str::to_owned),
            reg_a: b.reg_a.map(JsonTrs::from),
            reg_b: b.reg_b.map(JsonTrs::from),
            inv_bind: b.inv_bind.map(JsonInvBind::from),
            bind_quat: b.bind_quat,
            bind_pos: b.bind_pos,
        }
    }
}

/// Serializable JSON schema written to `mods\GotTwoApplesMP\skeleton_dump_<model>_<n>.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonSkeletonDump {
    pub schema_version: u32,
    pub model_hash: String,
    pub skel_ptr: String,
    pub part0_ptr: String,
    pub buf_ptr: String,
    pub part0_bones: i32,
    pub total_bones: i32,
    pub n_slots: i32,
    #[serde(default)]
    pub part_count: u16,
    pub entity_pos: [f32; 3],
    pub entity_heading_deg: f32,
    pub entity_up: [f32; 3],
    pub known_tags: Vec<JsonKnownTag>,
    pub bones: Vec<JsonBoneEntry>,
}

impl From<&SkeletonFullDump> for JsonSkeletonDump {
    fn from(d: &SkeletonFullDump) -> Self {
        Self {
            schema_version: 2,
            model_hash: format!("0x{:016X}", d.model_hash),
            skel_ptr: format!("0x{:X}", d.skel),
            part0_ptr: format!("0x{:X}", d.part0),
            buf_ptr: format!("0x{:X}", d.buf),
            part0_bones: d.part0_bones,
            total_bones: d.total_bones,
            n_slots: d.n_slots,
            part_count: d.part_count,
            entity_pos: d.entity_pos,
            entity_heading_deg: d.entity_heading_deg,
            entity_up: d.entity_up,
            known_tags: d
                .known_tags
                .iter()
                .map(|&(name, tag_hash, bone_idx)| JsonKnownTag {
                    name: name.to_owned(),
                    tag_hash,
                    bone_idx,
                })
                .collect(),
            bones: d.bones.iter().map(JsonBoneEntry::from).collect(),
        }
    }
}

/// Picks the next unused path `<dir>\skeleton_dump_<model_hex>_<n>.json` starting at `seq`.
pub fn next_dump_path(dir: &Path, model_hash: u64, seq_start: u32) -> (PathBuf, u32) {
    let mut n = seq_start.max(1);
    loop {
        let candidate = dir.join(format!("skeleton_dump_{model_hash:016x}_{n}.json"));
        if !candidate.exists() {
            return (candidate, n);
        }
        n = n.saturating_add(1);
        if n == u32::MAX {
            return (candidate, n);
        }
    }
}

/// Serializes `dump` as compact JSON (keeping 900+ bone full-skeleton dumps well under 2 MB)
/// and writes it to `path`, creating parent directories as needed.
pub fn write_dump_json(path: &Path, dump: &SkeletonFullDump) -> std::io::Result<usize> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let json_doc = JsonSkeletonDump::from(dump);
    let text = serde_json::to_string(&json_doc)
        .map_err(|e| std::io::Error::other(format!("serialize skeleton dump: {e}")))?;
    let bytes = text.len();
    std::fs::write(path, text)?;
    Ok(bytes)
}

/// Edge-triggered `Insert` (`0x2D`) full-skeleton dump controller running on `MainTick` while debug pose mode is on.
pub struct SkeletonDumper {
    key_vk: u32,
    key_was_down: bool,
    dump_dir: PathBuf,
    next_seq: u32,
}

impl SkeletonDumper {
    pub fn new(key_vk: u32, dump_dir: PathBuf) -> Self {
        Self {
            key_vk,
            key_was_down: false,
            dump_dir,
            next_seq: 1,
        }
    }

    pub fn tick(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        local_ped: u64,
        logger: &LogHandle,
    ) {
        if self.key_vk == 0 || (local_ped as usize) < USER_MIN_ADDR {
            return;
        }
        let down = crate::input::foreground_is_our_process()
            && crate::input::key_down(self.key_vk as i32);
        let pressed = down && !self.key_was_down;
        self.key_was_down = down;
        if !pressed {
            return;
        }

        let Some(tf) = read_matrix_veh(local_ped as usize, ctx.rvas) else {
            logger.warn("[POSE-DUMP] Cannot dump skeleton: local ped matrix unreadable");
            return;
        };
        let model_hash = read_ped_model_hash64(ctx, local_ped);
        let chain = resolve_ped_skeleton_chain(gt, ctx.base, ctx.rvas, local_ped);
        if !chain.is_valid() {
            logger.warn("[POSE-DUMP] Cannot dump skeleton: crSkeleton* unresolved");
            return;
        }
        let Some(dump) = collect_full_skeleton_dump(
            gt,
            ctx.base,
            ctx.rvas,
            chain.skel,
            model_hash,
            tf.pos,
            tf.heading_deg(),
            tf.up,
        ) else {
            logger.warn("[POSE-DUMP] Cannot dump skeleton: crSkeleton header unreadable");
            return;
        };

        let (path, used_n) = next_dump_path(&self.dump_dir, model_hash, self.next_seq);
        self.next_seq = used_n.saturating_add(1);
        let p0 = dump.part0_bones;
        let tot = dump.total_bones;
        let parts = dump.part_count;
        let ns = dump.n_slots;
        let tags = dump.known_tags.len();
        let log_bg = logger.clone();
        // Write file off MainTick so disk I/O never hitches gameplay.
        let _ = std::thread::Builder::new()
            .name("mp-skel-dump".into())
            .spawn(move || match write_dump_json(&path, &dump) {
                Ok(bytes) => {
                    log_bg.important(format!(
                        "[POSE-DUMP] Saved full skeleton dump to {} ({} KB, model=0x{:016X}, part0={}, total={}, parts={}, slots={}, tags={})",
                        path.display(),
                        bytes / 1024,
                        model_hash,
                        p0,
                        tot,
                        parts,
                        ns,
                        tags,
                    ));
                }
                Err(e) => {
                    log_bg.warn(format!(
                        "[POSE-DUMP] Failed to write {}: {e}",
                        path.display()
                    ));
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gottwoapples_game::ped::pose::{
        fk_from_local_trs, joaat_lower_const, quat_angle_deg, vec3_dist,
    };
    use tempfile::tempdir;

    #[test]
    fn skeleton_dump_json_roundtrips_and_fk_matches_logged_r2_fixture() {
        let dir = tempdir().expect("tempdir");
        let model = 0xB7B4_FC80_6678_D5D2u64;

        let dump = SkeletonFullDump {
            model_hash: model,
            skel: 0x11E7_1EF60,
            part0: 0x1100_00000,
            buf: 0x1200_00000,
            part0_bones: 4,
            total_bones: 5,
            n_slots: 5,
            part_count: 1,
            entity_pos: [-2348.95, -5535.43, 7.0],
            entity_heading_deg: 0.0,
            entity_up: [0.0, 0.0, 1.0],
            known_tags: vec![
                ("SKEL_ROOT", joaat_lower_const(b"SKEL_ROOT"), 0),
                ("SKEL_Pelvis", joaat_lower_const(b"SKEL_Pelvis"), 1),
            ],
            bones: vec![
                BoneDumpEntry {
                    index: 0,
                    parent: -1,
                    slot: 0,
                    part_index: 0,
                    attach_bone: 0,
                    tag_hash: Some(joaat_lower_const(b"SKEL_ROOT")),
                    tag_name: Some("SKEL_ROOT"),
                    reg_a: Some(RawTrs {
                        quat: [0.000, 0.000, 1.000, 0.000],
                        pos: [0.000, 0.012, 0.056],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    reg_b: Some(RawTrs {
                        quat: [0.000, 0.000, 1.000, 0.000],
                        pos: [0.000, 0.012, 0.056],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    inv_bind: None,
                    bind_quat: None,
                    bind_pos: None,
                },
                BoneDumpEntry {
                    index: 1,
                    parent: 0,
                    slot: 1,
                    part_index: 0,
                    attach_bone: 1,
                    tag_hash: Some(joaat_lower_const(b"SKEL_Pelvis")),
                    tag_name: Some("SKEL_Pelvis"),
                    reg_a: Some(RawTrs {
                        quat: [0.000, 0.707, -0.000, 0.707],
                        pos: [0.000, 0.000, 0.000],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    reg_b: Some(RawTrs {
                        quat: [-0.707, 0.000, 0.707, 0.000],
                        pos: [0.000, 0.012, 0.056],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    inv_bind: None,
                    bind_quat: None,
                    bind_pos: None,
                },
                BoneDumpEntry {
                    index: 2,
                    parent: 1,
                    slot: 2,
                    part_index: 0,
                    attach_bone: 2,
                    tag_hash: None,
                    tag_name: None,
                    reg_a: Some(RawTrs {
                        quat: [-0.023, 0.039, -0.016, 0.999],
                        pos: [0.094, 0.020, -0.093],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    reg_b: Some(RawTrs {
                        quat: [-0.734, -0.027, 0.679, -0.005],
                        pos: [0.093, -0.008, -0.038],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    inv_bind: None,
                    bind_quat: None,
                    bind_pos: None,
                },
                BoneDumpEntry {
                    index: 3,
                    parent: 2,
                    slot: 3,
                    part_index: 0,
                    attach_bone: 3,
                    tag_hash: None,
                    tag_name: None,
                    reg_a: Some(RawTrs {
                        quat: [0.000, 0.000, -0.050, 0.999],
                        pos: [0.446, 0.000, 0.000],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    reg_b: Some(RawTrs {
                        quat: [-0.732, -0.064, 0.678, 0.029],
                        pos: [0.128, 0.006, -0.482],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    inv_bind: None,
                    bind_quat: None,
                    bind_pos: None,
                },
                BoneDumpEntry {
                    index: 4,
                    parent: 1,
                    slot: 4,
                    part_index: 1,
                    attach_bone: 1,
                    tag_hash: None,
                    tag_name: None,
                    reg_a: Some(RawTrs {
                        quat: [0.0, 0.0, 0.0, 1.0],
                        pos: [0.0, 0.12, 0.0],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    reg_b: Some(RawTrs {
                        quat: [-0.707, 0.0, 0.707, 0.0],
                        pos: [0.0, -0.108, 0.056],
                        scale: [1.0, 1.0, 1.0],
                    }),
                    inv_bind: Some(InvBindCols {
                        c0: [1.0, 0.0, 0.0],
                        c1: [0.0, 1.0, 0.0],
                        c2: [0.0, 0.0, 1.0],
                        c3: [0.0, 0.108, -0.056],
                    }),
                    bind_quat: Some([0.0, 0.0, 0.0, 1.0]),
                    bind_pos: Some([0.0, -0.108, 0.056]),
                },
            ],
        };

        let (p1, n1) = next_dump_path(dir.path(), model, 1);
        assert_eq!(n1, 1);
        assert!(
            p1.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("skeleton_dump_b7b4fc806678d5d2_1.json")
        );
        let written_bytes = write_dump_json(&p1, &dump).expect("write dump 1");
        assert!(written_bytes > 0 && written_bytes < 2 * 1024 * 1024);

        // Second dump must auto-increment to _2 without overwriting _1.
        let (p2, n2) = next_dump_path(dir.path(), model, 1);
        assert_eq!(n2, 2);
        assert_ne!(p1, p2);

        // Parse JSON back and verify schema v2 fields + FK(Region A) == Region B.
        let text = std::fs::read_to_string(&p1).expect("read dump 1");
        let parsed: JsonSkeletonDump = serde_json::from_str(&text).expect("parse dump json");
        assert_eq!(parsed.schema_version, 2);
        assert_eq!(parsed.part0_bones, 4);
        assert_eq!(parsed.total_bones, 5);
        assert_eq!(parsed.part_count, 1);
        assert_eq!(parsed.bones.len(), 5);
        assert_eq!(parsed.bones[4].part_index, 1);
        assert_eq!(parsed.bones[4].attach_bone, 1);

        let parents: Vec<i16> = parsed.bones.iter().map(|b| b.parent).collect();
        let lq: Vec<[f32; 4]> = parsed
            .bones
            .iter()
            .map(|b| b.reg_a.as_ref().unwrap().quat)
            .collect();
        let lp: Vec<[f32; 3]> = parsed
            .bones
            .iter()
            .map(|b| b.reg_a.as_ref().unwrap().pos)
            .collect();
        let fk = fk_from_local_trs(&parents, &lq, &lp);
        for (i, b) in parsed.bones.iter().enumerate() {
            let reg_b = b.reg_b.as_ref().unwrap();
            assert!(quat_angle_deg(fk[i].quat, reg_b.quat) < 0.25);
            assert!(vec3_dist(fk[i].pos, reg_b.pos) < 0.002);
        }
    }

    #[test]
    fn full_950_bone_dump_stays_well_under_2mb() {
        let dir = tempdir().expect("tempdir");
        let total = 950usize;
        let part0 = 600usize;
        let bones: Vec<BoneDumpEntry> = (0..total)
            .map(|i| BoneDumpEntry {
                index: i,
                parent: if i == 0 { -1 } else { (i - 1) as i16 },
                slot: i as i16,
                part_index: if i < part0 { 0 } else { 1 },
                attach_bone: if i < part0 { i as i16 } else { 100 },
                tag_hash: (i < 50).then_some(0x1234_0000 + i as u32),
                tag_name: (i < 50).then_some("SKEL_Spine0"),
                reg_a: Some(RawTrs {
                    quat: [0.012345, -0.023456, 0.034567, 0.998765],
                    pos: [0.123456, -0.234567, 0.345678],
                    scale: [1.0, 1.0, 1.0],
                }),
                reg_b: Some(RawTrs {
                    quat: [-0.512345, 0.523456, -0.434567, 0.518765],
                    pos: [0.223456, -0.334567, 1.345678],
                    scale: [1.0, 1.0, 1.0],
                }),
                inv_bind: Some(InvBindCols {
                    c0: [0.991234, 0.012345, -0.023456],
                    c1: [-0.012345, 0.992345, 0.034567],
                    c2: [0.023456, -0.034567, 0.993456],
                    c3: [-0.123456, 0.234567, -1.345678],
                }),
                bind_quat: Some([-0.512345, 0.523456, -0.434567, 0.518765]),
                bind_pos: Some([0.223456, -0.334567, 1.345678]),
            })
            .collect();
        let dump = SkeletonFullDump {
            model_hash: 0x7993_ED5C_A897_8529,
            skel: 0x1_2345_6780,
            part0: 0x1_1000_0000,
            buf: 0x1_3000_0000,
            part0_bones: part0 as i32,
            total_bones: total as i32,
            n_slots: total as i32,
            part_count: 1,
            entity_pos: [100.0, 200.0, 10.0],
            entity_heading_deg: 45.0,
            entity_up: [0.0, 0.0, 1.0],
            known_tags: vec![],
            bones,
        };
        let path = dir.path().join("skeleton_dump_7993ed5ca8978529_1.json");
        let bytes = write_dump_json(&path, &dump).expect("write 950-bone dump");
        assert!(
            bytes < 2 * 1024 * 1024,
            "950-bone full dump was {} bytes (must be < 2 MB)",
            bytes
        );
    }
}
