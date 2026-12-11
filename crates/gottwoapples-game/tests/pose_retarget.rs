// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline pose retargeting & clothing-bone verification harness using real GTA VI `1.0.2.1`
//! skeleton dumps (`tests/fixtures/*.json`) plus synthetic cross-model / NPC topology stress cases.
//!
//! Fixtures captured from live gameplay:
//! - `jason_standing.json` / `jason_midjump.json` (model `0xFBF1DAE41545B75D`, `part0=560`, `total=851`)
//! - `lucia_standing.json` / `lucia_midjump.json` (model `0x7993ED5CA8978529`, `part0=596`, `total=918`)

use std::collections::HashMap;
use std::path::PathBuf;

use gottwoapples_game::ped::pose::{
    BoneTransform, PALETTE_IDX_L_FOOT, PALETTE_IDX_PELVIS, PALETTE_IDX_R_FOOT, PALETTE_IDX_ROOT,
    PALETTE_LEN, POSE_PALETTE_V1, QUAT_IDENTITY, Quat, RetargetMode, SkeletonBindModel, Vec3,
    apply_exact_local_pose_pure, apply_reconstructed_pose_pure, bind_pos_from_inv,
    bind_quat_from_inv, build_clothing_bone_map, capture_canonical_pose,
    capture_exact_local_pose_for_dst_into, fk_from_local_trs, fk_from_local_trs_scaled,
    part0_skeletons_match, quat_angle_deg, quat_conj, quat_from_axis_angle, quat_mul,
    quat_normalize, quat_rot, reconstruct_canonical_rotations, vec3_add, vec3_dist, vec3_dot,
    vec3_len, vec3_sub, LocalPoseFrame,
};

// ---------------------------------------------------------------------------
// Minimal Zero-Dependency JSON Parser for Dump Fixtures
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum JsonVal {
    Null,
    Bool,
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(HashMap<String, JsonVal>),
}

impl JsonVal {
    fn as_obj(&self) -> &HashMap<String, JsonVal> {
        match self {
            JsonVal::Obj(m) => m,
            _ => panic!("expected JSON object"),
        }
    }
    fn as_arr(&self) -> &[JsonVal] {
        match self {
            JsonVal::Arr(v) => v,
            _ => panic!("expected JSON array"),
        }
    }
    fn as_str(&self) -> &str {
        match self {
            JsonVal::Str(s) => s,
            _ => panic!("expected JSON string"),
        }
    }
    fn as_f64(&self) -> f64 {
        match self {
            JsonVal::Num(n) => *n,
            _ => panic!("expected JSON number"),
        }
    }
    fn as_i64(&self) -> i64 {
        self.as_f64() as i64
    }
    fn is_null(&self) -> bool {
        matches!(self, JsonVal::Null)
    }
    fn as_vec3(&self) -> Vec3 {
        let a = self.as_arr();
        [a[0].as_f64() as f32, a[1].as_f64() as f32, a[2].as_f64() as f32]
    }
    fn as_quat(&self) -> Quat {
        let a = self.as_arr();
        [
            a[0].as_f64() as f32,
            a[1].as_f64() as f32,
            a[2].as_f64() as f32,
            a[3].as_f64() as f32,
        ]
    }
}

struct JsonParser<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(s: &'a str) -> JsonVal {
        let mut p = Self {
            b: s.as_bytes(),
            pos: 0,
        };
        p.parse_val()
    }

    fn skip_ws(&mut self) {
        while self.pos < self.b.len() && self.b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_val(&mut self) -> JsonVal {
        self.skip_ws();
        match self.b[self.pos] {
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b'"' => JsonVal::Str(self.parse_str()),
            b't' => {
                self.pos += 4;
                JsonVal::Bool
            }
            b'f' => {
                self.pos += 5;
                JsonVal::Bool
            }
            b'n' => {
                self.pos += 4;
                JsonVal::Null
            }
            _ => JsonVal::Num(self.parse_num()),
        }
    }

    fn parse_str(&mut self) -> String {
        assert_eq!(self.b[self.pos], b'"');
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            self.pos += 1;
            if c == b'"' {
                return out;
            }
            if c == b'\\' {
                let esc = self.b[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => out.push(esc as char),
                }
            } else {
                out.push(c as char);
            }
        }
        panic!("unterminated JSON string");
    }

    fn parse_num(&mut self) -> f64 {
        let start = self.pos;
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        std::str::from_utf8(&self.b[start..self.pos])
            .unwrap()
            .parse::<f64>()
            .unwrap()
    }

    fn parse_arr(&mut self) -> JsonVal {
        assert_eq!(self.b[self.pos], b'[');
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            if self.b[self.pos] == b']' {
                self.pos += 1;
                return JsonVal::Arr(out);
            }
            out.push(self.parse_val());
            self.skip_ws();
            if self.b[self.pos] == b',' {
                self.pos += 1;
            } else {
                assert_eq!(self.b[self.pos], b']');
                self.pos += 1;
                return JsonVal::Arr(out);
            }
        }
    }

    fn parse_obj(&mut self) -> JsonVal {
        assert_eq!(self.b[self.pos], b'{');
        self.pos += 1;
        let mut out = HashMap::new();
        loop {
            self.skip_ws();
            if self.b[self.pos] == b'}' {
                self.pos += 1;
                return JsonVal::Obj(out);
            }
            let k = self.parse_str();
            self.skip_ws();
            assert_eq!(self.b[self.pos], b':');
            self.pos += 1;
            let v = self.parse_val();
            out.insert(k, v);
            self.skip_ws();
            if self.b[self.pos] == b',' {
                self.pos += 1;
            } else {
                assert_eq!(self.b[self.pos], b'}');
                self.pos += 1;
                return JsonVal::Obj(out);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fixture Loader & Geometric Evaluation Helpers
// ---------------------------------------------------------------------------

struct LoadedDump {
    part0_bones: usize,
    parents: Vec<i16>,
    reg_a_q: Vec<Quat>,
    reg_a_p: Vec<Vec3>,
    reg_a_s: Vec<Vec3>,
    reg_b: Vec<BoneTransform>,
    bind_q_dump: Vec<Quat>,
    bind_p_dump: Vec<Vec3>,
    inv_bind_cols: Vec<Option<(Vec3, Vec3, Vec3, Vec3)>>,
    bind: SkeletonBindModel,
    tag_to_bone: HashMap<String, usize>,
}

fn load_fixture(name: &str) -> LoadedDump {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
    let root = JsonParser::parse(&text);
    let obj = root.as_obj();
    let part0_bones = obj["part0_bones"].as_i64() as usize;
    let bones = obj["bones"].as_arr();
    let nb = bones.len();

    let mut parents = vec![-1i16; nb];
    let mut reg_a_q = vec![QUAT_IDENTITY; nb];
    let mut reg_a_p = vec![[0.0f32; 3]; nb];
    let mut reg_a_s = vec![[1.0f32; 3]; nb];
    let mut reg_b = vec![BoneTransform::default(); nb];
    let mut q_bind = vec![QUAT_IDENTITY; nb];
    let mut p_bind = vec![[0.0f32; 3]; nb];
    let mut bind_q_dump = vec![QUAT_IDENTITY; nb];
    let mut bind_p_dump = vec![[0.0f32; 3]; nb];
    let mut bind_valid = vec![false; nb];
    let mut inv_bind_cols = vec![None; nb];

    for bval in bones {
        let bo = bval.as_obj();
        let idx = bo["index"].as_i64() as usize;
        parents[idx] = bo["parent"].as_i64() as i16;
        if let Some(ra) = bo.get("reg_a").filter(|v| !v.is_null()) {
            let rao = ra.as_obj();
            reg_a_q[idx] = quat_normalize(rao["quat"].as_quat());
            reg_a_p[idx] = rao["pos"].as_vec3();
            reg_a_s[idx] = rao["scale"].as_vec3();
        }
        if let Some(rb) = bo.get("reg_b").filter(|v| !v.is_null()) {
            let rbo = rb.as_obj();
            reg_b[idx] = BoneTransform {
                quat: quat_normalize(rbo["quat"].as_quat()),
                pos: rbo["pos"].as_vec3(),
            };
        }
        if let Some(ib) = bo.get("inv_bind").filter(|v| !v.is_null()) {
            let ibo = ib.as_obj();
            let c0 = ibo["c0"].as_vec3();
            let c1 = ibo["c1"].as_vec3();
            let c2 = ibo["c2"].as_vec3();
            let c3 = ibo["c3"].as_vec3();
            inv_bind_cols[idx] = Some((c0, c1, c2, c3));
            q_bind[idx] = bind_quat_from_inv(c0, c1, c2);
            p_bind[idx] = bind_pos_from_inv(c0, c1, c2, c3);
            bind_valid[idx] = true;
        }
        if let Some(bq) = bo.get("bind_quat").filter(|v| !v.is_null()) {
            bind_q_dump[idx] = quat_normalize(bq.as_quat());
        }
        if let Some(bp) = bo.get("bind_pos").filter(|v| !v.is_null()) {
            bind_p_dump[idx] = bp.as_vec3();
        }
    }

    let mut tag_to_bone = HashMap::new();
    for kt in obj["known_tags"].as_arr() {
        let ko = kt.as_obj();
        tag_to_bone.insert(ko["name"].as_str().to_owned(), ko["bone_idx"].as_i64() as usize);
    }

    let mut pal = [-1i16; PALETTE_LEN];
    for (k, spec) in POSE_PALETTE_V1.iter().enumerate() {
        if let Some(&b) = tag_to_bone.get(spec.name)
            && b < nb
        {
            pal[k] = b as i16;
        }
    }

    let bind = SkeletonBindModel::build_with_part0_and_validity(
        part0_bones,
        parents.clone(),
        q_bind,
        p_bind,
        bind_valid,
        pal,
    );

    LoadedDump {
        part0_bones,
        parents,
        reg_a_q,
        reg_a_p,
        reg_a_s,
        reg_b,
        bind_q_dump,
        bind_p_dump,
        inv_bind_cols,
        bind,
        tag_to_bone,
    }
}

fn dir_angle_deg(a: Vec3, b: Vec3) -> f32 {
    let la = vec3_len(a);
    let lb = vec3_len(b);
    assert!(la > 1e-4 && lb > 1e-4, "degenerate direction vector");
    (vec3_dot(a, b) / (la * lb)).clamp(-1.0, 1.0).acos().to_degrees()
}

fn vec3_cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Knee flexion angle in degrees (0° = straight leg, 90° = right-angle bend) and bend-plane normal.
fn knee_flexion(hip: Vec3, knee: Vec3, foot: Vec3) -> (f32, Vec3) {
    let u = vec3_sub(knee, hip);
    let l = vec3_sub(foot, knee);
    let ang = dir_angle_deg(u, l);
    let n = vec3_cross(u, l);
    (ang, n)
}

/// Attaches a multi-part clothing sub-skeleton onto `bind` and returns the extended bind model
/// plus rest object-space transforms for all bones `0..new_total`.
fn attach_clothing_parts(
    base: &SkeletonBindModel,
    base_live: &[BoneTransform],
    specs: &[(usize, Vec<(Quat, Vec3)>)], // (part0_attach_bone, chain of (local_q, local_p))
) -> (SkeletonBindModel, Vec<BoneTransform>, Vec<BoneTransform>) {
    let mut bind = base.clone();
    let mut sub_parents = Vec::new();
    let mut sub_q_bind = Vec::new();
    let mut sub_p_bind = Vec::new();
    let mut sub_valid = Vec::new();
    let mut live_out = base_live.to_vec();

    for (attach, chain) in specs {
        let mut parent_idx = *attach;
        let mut parent_rest_q = bind.q_bind_obj[*attach];
        let mut parent_rest_p = bind.p_bind_obj[*attach];
        let mut parent_live_q = live_out[*attach].quat;
        let mut parent_live_p = live_out[*attach].pos;

        for &(lq, lp) in chain {
            let lq_n = quat_normalize(lq);
            let rq = quat_normalize(quat_mul(parent_rest_q, lq_n));
            let rp = vec3_add(parent_rest_p, quat_rot(parent_rest_q, lp));
            let cur_q = quat_normalize(quat_mul(parent_live_q, lq_n));
            let cur_p = vec3_add(parent_live_p, quat_rot(parent_live_q, lp));

            let new_idx = bind.part0_bones + sub_parents.len();
            sub_parents.push(parent_idx as i16);
            sub_q_bind.push(rq);
            sub_p_bind.push(rp);
            sub_valid.push(true);
            live_out.push(BoneTransform {
                quat: cur_q,
                pos: cur_p,
            });

            parent_idx = new_idx;
            parent_rest_q = rq;
            parent_rest_p = rp;
            parent_live_q = cur_q;
            parent_live_p = cur_p;
        }
    }

    bind.update_sub_skeleton_with_bind(&sub_parents, &sub_q_bind, &sub_p_bind, &sub_valid);
    let rest_all: Vec<BoneTransform> = (0..bind.total_bones)
        .map(|b| BoneTransform {
            quat: bind.q_bind_obj[b],
            pos: bind.p_bind_obj[b],
        })
        .collect();
    (bind, rest_all, live_out)
}

/// Checks all cross-model retarget quality criteria between `src_bones` and `dst_posed`.
fn assert_retarget_quality(
    label: &str,
    src_bind: &SkeletonBindModel,
    src_bones: &[BoneTransform],
    dst_bind: &SkeletonBindModel,
    dst_posed: &[BoneTransform],
    max_dir_err_deg: f32,
) {
    let sp = src_bones[src_bind.palette_bone_idx[PALETTE_IDX_PELVIS] as usize].pos;
    let dp = dst_posed[dst_bind.palette_bone_idx[PALETTE_IDX_PELVIS] as usize].pos;

    // 1. Foot / hand / head world directions vs. pelvis within ~10° of source.
    let check_bones: &[(usize, &str)] = &[
        (11, "SKEL_Head"),
        (15, "SKEL_L_Hand"),
        (19, "SKEL_R_Hand"),
        (PALETTE_IDX_L_FOOT, "SKEL_L_Foot"),
        (PALETTE_IDX_R_FOOT, "SKEL_R_Foot"),
    ];
    for &(pal_k, name) in check_bones {
        let sb = src_bind.palette_bone_idx[pal_k] as usize;
        let db = dst_bind.palette_bone_idx[pal_k] as usize;
        let sv = vec3_sub(src_bones[sb].pos, sp);
        let dv = vec3_sub(dst_posed[db].pos, dp);
        let err = dir_angle_deg(sv, dv);
        assert!(
            err < max_dir_err_deg,
            "[{label}] {name} direction vs pelvis error {err:.2}° exceeded {max_dir_err_deg}°"
        );
    }

    // 2. Knees bend by the same angle AND in the same direction (hinge plane).
    let legs: &[(&str, usize, usize, usize)] = &[
        ("L_Knee", 20, 21, PALETTE_IDX_L_FOOT),
        ("R_Knee", 24, 25, PALETTE_IDX_R_FOOT),
    ];
    for &(name, hip_k, knee_k, foot_k) in legs {
        let (s_ang, s_n) = knee_flexion(
            src_bones[src_bind.palette_bone_idx[hip_k] as usize].pos,
            src_bones[src_bind.palette_bone_idx[knee_k] as usize].pos,
            src_bones[src_bind.palette_bone_idx[foot_k] as usize].pos,
        );
        let (d_ang, d_n) = knee_flexion(
            dst_posed[dst_bind.palette_bone_idx[hip_k] as usize].pos,
            dst_posed[dst_bind.palette_bone_idx[knee_k] as usize].pos,
            dst_posed[dst_bind.palette_bone_idx[foot_k] as usize].pos,
        );
        assert!(
            (s_ang - d_ang).abs() < 2.5,
            "[{label}] {name} bend angle mismatch: src={s_ang:.2}° dst={d_ang:.2}°"
        );
        // When bent meaningfully (> 15°), the knee bend plane normal must point the same way!
        if s_ang > 15.0 {
            let normal_err = dir_angle_deg(s_n, d_n);
            assert!(
                normal_err < 12.0,
                "[{label}] {name} bent the wrong way (bend-plane normal err {normal_err:.2}°)"
            );
        }
    }

    // 3. No spine/pelvis separation or chest-fold: Head stays cleanly above Pelvis in standing/jump.
    let d_head = dst_posed[dst_bind.palette_bone_idx[11] as usize].pos;
    assert!(
        d_head[2] > dp[2] + 0.35,
        "[{label}] head collapsed toward pelvis: head_z={:.3} pelvis_z={:.3}",
        d_head[2],
        dp[2]
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn real_dumps_inv_bind_and_scaled_fk_match_region_b() {
    for fname in [
        "jason_standing.json",
        "jason_midjump.json",
        "lucia_standing.json",
        "lucia_midjump.json",
    ] {
        let d = load_fixture(fname);
        assert!(d.bind.is_humanoid(), "{fname} must be humanoid");
        assert!(d.bind.mapped_core_count >= 29, "{fname} core count");

        // Verify verified GTA VI 1.0.2.1 sibling topology: SKEL_Pelvis & SKEL_Spine_Root both
        // parented to SKEL_ROOT, and clavicles parented to SKEL_Spine6.
        let root_b = d.tag_to_bone["SKEL_ROOT"] as i16;
        let pelv_b = d.tag_to_bone["SKEL_Pelvis"];
        let sroot_b = d.tag_to_bone["SKEL_Spine_Root"];
        let sp6_b = d.tag_to_bone["SKEL_Spine6"] as i16;
        assert_eq!(d.parents[pelv_b], root_b, "{fname}: Pelvis parent");
        assert_eq!(d.parents[sroot_b], root_b, "{fname}: Spine_Root parent");
        assert_eq!(d.parents[d.tag_to_bone["SKEL_L_Clavicle"]], sp6_b);
        assert_eq!(d.parents[d.tag_to_bone["SKEL_R_Clavicle"]], sp6_b);

        // Verify inv_bind decomposition matches dumped bind_quat/bind_pos for every bone.
        for b in 0..d.part0_bones {
            if d.inv_bind_cols[b].is_some() {
                assert!(
                    quat_angle_deg(d.bind.q_bind_obj[b], d.bind_q_dump[b]) < 0.02,
                    "{fname} bone {b} bind_quat mismatch"
                );
                assert!(
                    vec3_dist(d.bind.p_bind_obj[b], d.bind_p_dump[b]) < 0.0005,
                    "{fname} bone {b} bind_pos mismatch"
                );
            }
        }

        // Verify scaled FK from Region A reproduces Region B across all `part0` bones!
        let fk = fk_from_local_trs_scaled(&d.parents, &d.reg_a_q, &d.reg_a_p, &d.reg_a_s);
        let mut max_q_err = 0.0f32;
        let mut max_p_err = 0.0f32;
        for b in 0..d.part0_bones {
            max_q_err = max_q_err.max(quat_angle_deg(fk[b].quat, d.reg_b[b].quat));
            max_p_err = max_p_err.max(vec3_dist(fk[b].pos, d.reg_b[b].pos));
        }
        assert!(
            max_q_err < 0.1,
            "{fname} FK quat max err {max_q_err:.4}° exceeded 0.1°"
        );
        assert!(
            max_p_err < 0.001,
            "{fname} FK pos max err {max_p_err:.5} m exceeded 1 mm"
        );
    }
}

#[test]
fn real_same_model_exact_local_plus_clothing_copy_and_rigid_fallback() {
    let j_stand = load_fixture("jason_standing.json");
    let j_jump = load_fixture("jason_midjump.json");
    assert!(part0_skeletons_match(&j_jump.bind, &j_stand.bind));

    let sp3 = j_jump.tag_to_bone["SKEL_Spine3"];
    let pelv = j_jump.tag_to_bone["SKEL_Pelvis"];
    let head = j_jump.tag_to_bone["SKEL_Head"];

    let shirt_chain = vec![
        (quat_from_axis_angle([0.0, 1.0, 0.0], 0.14), [0.02, 0.11, -0.03]),
        (quat_from_axis_angle([1.0, 0.0, 0.0], -0.10), [0.00, 0.03, -0.22]),
        (quat_from_axis_angle([0.0, 0.0, 1.0], 0.08), [0.01, -0.02, -0.20]),
    ];
    let shorts_chain = vec![
        (quat_from_axis_angle([1.0, 0.0, 0.0], 0.06), [0.04, 0.03, -0.10]),
        (quat_from_axis_angle([0.0, 1.0, 0.0], -0.05), [0.02, 0.01, -0.18]),
    ];
    let hat_chain = vec![
        (quat_from_axis_angle([0.0, 0.0, 1.0], 0.20), [0.00, 0.02, 0.14]),
        (quat_from_axis_angle([1.0, 0.0, 0.0], 0.05), [0.00, 0.08, 0.02]),
    ];

    // Source (jumping Jason) wears shorts + shirt.
    let (src_bind, _, mut src_live) = attach_clothing_parts(
        &j_jump.bind,
        &j_jump.reg_b,
        &[(pelv, shorts_chain.clone()), (sp3, shirt_chain.clone())],
    );
    // Simulate lively cloth physics flutter on source's shirt chain (`562..565`) during jump!
    let src_shirt_start = j_jump.part0_bones + 2;
    let flutter_q = quat_from_axis_angle([1.0, 0.0, 0.0], 0.55);
    let flutter_p = [0.03, 0.15, -0.01];
    src_live[src_shirt_start] = BoneTransform {
        quat: quat_normalize(quat_mul(src_live[sp3].quat, flutter_q)),
        pos: vec3_add(src_live[sp3].pos, quat_rot(src_live[sp3].quat, flutter_p)),
    };
    for step in 1..3 {
        let cur = src_shirt_start + step;
        let par = cur - 1;
        let (lq, lp) = shirt_chain[step];
        src_live[cur] = BoneTransform {
            quat: quat_normalize(quat_mul(src_live[par].quat, quat_normalize(lq))),
            pos: vec3_add(src_live[par].pos, quat_rot(src_live[par].quat, lp)),
        };
    }

    // Destination (standing Jason copy) wears the SAME shirt (in a DIFFERENT part order!) + an
    // UNMATCHED hat (not worn by source).
    let (dst_bind, _dst_rest, mut dst_live) = attach_clothing_parts(
        &j_stand.bind,
        &j_stand.reg_b,
        &[(sp3, shirt_chain.clone()), (head, hat_chain.clone())],
    );
    // Give copy's hat bone a live non-bind rotation to verify unmatched clothing rigidly follows
    // the attach bone's LIVE pose (preserving live drape instead of freezing to bind)!
    let dst_hat_start = j_stand.part0_bones + 3;
    dst_live[dst_hat_start].quat = quat_from_axis_angle([0.0, 1.0, 0.0], 1.1);
    dst_live[dst_hat_start + 1].quat =
        quat_normalize(quat_mul(dst_live[dst_hat_start].quat, hat_chain[1].0));
    dst_live[dst_hat_start + 1].pos = vec3_add(
        dst_live[dst_hat_start].pos,
        quat_rot(dst_live[dst_hat_start].quat, hat_chain[1].1),
    );

    // Without verified parent tag chains, EVERY clothing bone defaults to LIVE-relative reattach.
    let cmap_unverified = build_clothing_bone_map(&src_bind, &dst_bind, None, None);
    assert_eq!(cmap_unverified.matched_parts, 0);
    assert_eq!(cmap_unverified.copied_clothing_bones, 0);
    assert_eq!(cmap_unverified.rigid_clothing_bones, 5);

    // With verified parent tag chains for the shirt (`0x5001..0x5003` on Spine3), reordered shirt
    // matches cleanly while unmatched hat (`0x6001..0x6002`) stays on LIVE-relative reattach.
    let mut src_tags = vec![0u32; src_bind.total_bones];
    src_tags[j_jump.part0_bones] = 0x4001;
    src_tags[j_jump.part0_bones + 1] = 0x4002;
    src_tags[src_shirt_start] = 0x5001;
    src_tags[src_shirt_start + 1] = 0x5002;
    src_tags[src_shirt_start + 2] = 0x5003;
    let mut dst_tags = vec![0u32; dst_bind.total_bones];
    dst_tags[j_stand.part0_bones] = 0x5001;
    dst_tags[j_stand.part0_bones + 1] = 0x5002;
    dst_tags[j_stand.part0_bones + 2] = 0x5003;
    dst_tags[dst_hat_start] = 0x6001;
    dst_tags[dst_hat_start + 1] = 0x6002;

    let cmap = build_clothing_bone_map(&src_bind, &dst_bind, Some(&src_tags), Some(&dst_tags));
    assert_eq!(cmap.matched_parts, 1);
    assert_eq!(cmap.total_parts, 2);
    assert_eq!(cmap.copied_clothing_bones, 3);
    assert_eq!(cmap.rigid_clothing_bones, 2);

    let src_valid = vec![true; src_bind.total_bones];
    let mut frame = LocalPoseFrame::default();
    assert!(capture_exact_local_pose_for_dst_into(
        &src_bind,
        &dst_bind,
        Some(&cmap),
        &src_live,
        &src_valid,
        QUAT_IDENTITY,
        &mut frame,
    ));
    let applied = apply_exact_local_pose_pure(&dst_bind, &frame, &dst_live, 1.0);

    // 1. All 560 real part0 bones match `jason_midjump` within 0.05° / 1 mm.
    for b in 0..j_stand.part0_bones {
        assert!(
            quat_angle_deg(applied[b].quat, src_live[b].quat) < 0.05,
            "part0 bone {b} quat err"
        );
        assert!(
            vec3_dist(applied[b].pos, src_live[b].pos) < 0.001,
            "part0 bone {b} pos err"
        );
    }

    // 2. Matched reordered shirt (dst 560..563 -> src 562..565) copies cloth flutter 1:1!
    for step in 0..3 {
        let d_b = j_stand.part0_bones + step;
        let s_b = src_shirt_start + step;
        assert!(
            quat_angle_deg(applied[d_b].quat, src_live[s_b].quat) < 0.05,
            "copied shirt bone {step} quat err"
        );
        assert!(
            vec3_dist(applied[d_b].pos, src_live[s_b].pos) < 0.0005,
            "copied shirt bone {step} pos err"
        );
    }

    // 3. Unmatched hat (dst 563..565) follows posed Head rigidly from its LIVE pose
    //    (`obj_attach_new * inv(obj_attach_live) * obj_clothing_live`), NOT bind!
    let head_delta = quat_mul(applied[head].quat, quat_conj(dst_live[head].quat));
    for step in 0..2 {
        let d_b = dst_hat_start + step;
        let want_q = quat_normalize(quat_mul(head_delta, dst_live[d_b].quat));
        let want_p = vec3_add(
            applied[head].pos,
            quat_rot(head_delta, vec3_sub(dst_live[d_b].pos, dst_live[head].pos)),
        );
        assert!(
            quat_angle_deg(applied[d_b].quat, want_q) < 0.05,
            "rigid hat bone {step} quat err"
        );
        assert!(
            vec3_dist(applied[d_b].pos, want_p) < 0.0005,
            "rigid hat bone {step} pos err"
        );
    }
}

#[test]
fn real_cross_model_jason_to_lucia_standing_midjump_rest_and_clothing() {
    let j_stand = load_fixture("jason_standing.json");
    let j_jump = load_fixture("jason_midjump.json");
    let l_stand = load_fixture("lucia_standing.json");
    let l_jump = load_fixture("lucia_midjump.json");
    assert!(!part0_skeletons_match(&j_stand.bind, &l_stand.bind));

    // Attach a MetaPed shirt onto Lucia to verify clothing follows cross-model poses rigidly!
    let l_sp3 = l_stand.tag_to_bone["SKEL_Spine3"];
    let l_shirt = vec![
        (quat_from_axis_angle([0.0, 1.0, 0.0], 0.12), [0.01, 0.10, -0.02]),
        (quat_from_axis_angle([1.0, 0.0, 0.0], -0.08), [0.00, 0.02, -0.20]),
    ];
    let (lucia_bind, lucia_rest, lucia_live) =
        attach_clothing_parts(&l_stand.bind, &l_stand.reg_b, &[(l_sp3, l_shirt)]);

    // 1. Jason standing -> Lucia.
    let cap_stand = capture_canonical_pose(
        &j_stand.bind,
        &j_stand.reg_b,
        QUAT_IDENTITY,
        RetargetMode::default(),
    )
    .expect("capture Jason standing");
    assert_eq!(cap_stand.mode, RetargetMode::RestNormalized);
    let recon_stand = reconstruct_canonical_rotations(&cap_stand, &lucia_bind);
    let posed_stand = apply_reconstructed_pose_pure(&lucia_bind, &recon_stand, &lucia_live, 1.0);
    assert_retarget_quality(
        "Jason_stand -> Lucia",
        &j_stand.bind,
        &j_stand.reg_b,
        &lucia_bind,
        &posed_stand,
        10.0,
    );

    // 2. Jason mid-jump -> Lucia.
    let cap_jump = capture_canonical_pose(
        &j_jump.bind,
        &j_jump.reg_b,
        QUAT_IDENTITY,
        RetargetMode::default(),
    )
    .expect("capture Jason mid-jump");
    let recon_jump = reconstruct_canonical_rotations(&cap_jump, &lucia_bind);
    let posed_jump = apply_reconstructed_pose_pure(&lucia_bind, &recon_jump, &lucia_live, 1.0);
    assert_retarget_quality(
        "Jason_jump -> Lucia",
        &j_jump.bind,
        &j_jump.reg_b,
        &lucia_bind,
        &posed_jump,
        10.0,
    );

    // Pelvis height during jump must match real Lucia mid-jump fixture within 2 cm!
    let l_pelv = lucia_bind.pelvis_bone_idx as usize;
    let real_lucia_jump_z = l_jump.reg_b[l_pelv].pos[2];
    let retargeted_lucia_jump_z = posed_jump[l_pelv].pos[2];
    assert!(
        (retargeted_lucia_jump_z - real_lucia_jump_z).abs() < 0.02,
        "Lucia jump pelvis Z {retargeted_lucia_jump_z:.3} m vs real {real_lucia_jump_z:.3} m"
    );

    // Verify Lucia's clothing sub-skeleton bones followed Spine3 rigidly during jump!
    let sp3_delta = quat_mul(posed_jump[l_sp3].quat, quat_conj(lucia_rest[l_sp3].quat));
    for c_b in l_stand.part0_bones..lucia_bind.total_bones {
        let want_q = quat_normalize(quat_mul(sp3_delta, lucia_rest[c_b].quat));
        let want_p = vec3_add(
            posed_jump[l_sp3].pos,
            quat_rot(sp3_delta, vec3_sub(lucia_rest[c_b].pos, lucia_rest[l_sp3].pos)),
        );
        assert!(quat_angle_deg(posed_jump[c_b].quat, want_q) < 0.05);
        assert!(vec3_dist(posed_jump[c_b].pos, want_p) < 0.0005);
    }

    // 3. Rest-pose sanity check: when Jason is at his exact bind rest pose, NO bone on Lucia may
    //    flip > 90° from Lucia's own rest pose (must be ~0° across the whole body!).
    let jason_rest: Vec<BoneTransform> = (0..j_stand.bind.total_bones)
        .map(|b| BoneTransform {
            quat: j_stand.bind.q_bind_obj[b],
            pos: j_stand.bind.p_bind_obj[b],
        })
        .collect();
    let cap_rest = capture_canonical_pose(
        &j_stand.bind,
        &jason_rest,
        QUAT_IDENTITY,
        RetargetMode::RestNormalized,
    )
    .expect("capture Jason rest");
    let recon_rest = reconstruct_canonical_rotations(&cap_rest, &lucia_bind);
    let posed_rest = apply_reconstructed_pose_pure(&lucia_bind, &recon_rest, &lucia_live, 1.0);
    for entry in &lucia_bind.topo_entries {
        let b = entry.bone_idx as usize;
        if lucia_bind.bind_valid[b] {
            let flip_deg = quat_angle_deg(posed_rest[b].quat, lucia_rest[b].quat);
            assert!(
                flip_deg < 1.0,
                "Lucia bone {b} flipped {flip_deg:.2}° from rest when Jason was at rest"
            );
        }
    }
}

#[test]
fn real_cross_model_lucia_to_jason_standing_midjump_and_rest() {
    let j_stand = load_fixture("jason_standing.json");
    let j_jump = load_fixture("jason_midjump.json");
    let l_stand = load_fixture("lucia_standing.json");
    let l_jump = load_fixture("lucia_midjump.json");

    // 1. Lucia standing -> Jason.
    let cap_stand = capture_canonical_pose(
        &l_stand.bind,
        &l_stand.reg_b,
        QUAT_IDENTITY,
        RetargetMode::RestNormalized,
    )
    .expect("capture Lucia standing");
    let recon_stand = reconstruct_canonical_rotations(&cap_stand, &j_stand.bind);
    let posed_stand =
        apply_reconstructed_pose_pure(&j_stand.bind, &recon_stand, &j_stand.reg_b, 1.0);
    assert_retarget_quality(
        "Lucia_stand -> Jason",
        &l_stand.bind,
        &l_stand.reg_b,
        &j_stand.bind,
        &posed_stand,
        10.0,
    );

    // 2. Lucia mid-jump -> Jason.
    let cap_jump = capture_canonical_pose(
        &l_jump.bind,
        &l_jump.reg_b,
        QUAT_IDENTITY,
        RetargetMode::RestNormalized,
    )
    .expect("capture Lucia mid-jump");
    let recon_jump = reconstruct_canonical_rotations(&cap_jump, &j_stand.bind);
    let posed_jump = apply_reconstructed_pose_pure(&j_stand.bind, &recon_jump, &j_stand.reg_b, 1.0);
    assert_retarget_quality(
        "Lucia_jump -> Jason",
        &l_jump.bind,
        &l_jump.reg_b,
        &j_stand.bind,
        &posed_jump,
        10.0,
    );

    // Pelvis height during jump matches real Jason mid-jump fixture within 2 cm!
    let j_pelv = j_stand.bind.pelvis_bone_idx as usize;
    let real_jason_jump_z = j_jump.reg_b[j_pelv].pos[2];
    let retargeted_jason_jump_z = posed_jump[j_pelv].pos[2];
    assert!(
        (retargeted_jason_jump_z - real_jason_jump_z).abs() < 0.02,
        "Jason jump pelvis Z {retargeted_jason_jump_z:.3} m vs real {real_jason_jump_z:.3} m"
    );

    // 3. Rest-pose check: Lucia at bind rest -> zero Jason bones flip > 90° (actually < 1°).
    let lucia_rest: Vec<BoneTransform> = (0..l_stand.bind.total_bones)
        .map(|b| BoneTransform {
            quat: l_stand.bind.q_bind_obj[b],
            pos: l_stand.bind.p_bind_obj[b],
        })
        .collect();
    let cap_rest = capture_canonical_pose(
        &l_stand.bind,
        &lucia_rest,
        QUAT_IDENTITY,
        RetargetMode::RestNormalized,
    )
    .expect("capture Lucia rest");
    let recon_rest = reconstruct_canonical_rotations(&cap_rest, &j_stand.bind);
    let posed_rest = apply_reconstructed_pose_pure(&j_stand.bind, &recon_rest, &j_stand.reg_b, 1.0);
    for entry in &j_stand.bind.topo_entries {
        let b = entry.bone_idx as usize;
        if j_stand.bind.bind_valid[b] {
            let flip_deg = quat_angle_deg(posed_rest[b].quat, j_stand.bind.q_bind_obj[b]);
            assert!(
                flip_deg < 1.0,
                "Jason bone {b} flipped {flip_deg:.2}° from rest when Lucia was at rest"
            );
        }
    }
}

#[test]
fn synthetic_npc_flipped_pelvis_rotated_axes_and_extra_chain_bones() {
    // Models an ambient NPC like `0x1EB9238F686A8FFC` (log: Pelvis bind axes rotated 180°,
    // Spine4..6 missing, arm axes rotated 90°, plus extra unmapped intermediate spine & thigh
    // bones that carry a stale 45° idle twist before retargeting).
    let j_jump = load_fixture("jason_midjump.json");
    let j_stand = load_fixture("jason_standing.json");

    // 26-bone synthetic NPC in Jason's world coordinate system (Z up, -Y forward in bind pose):
    // 0: SKEL_ROOT
    // 1: SKEL_Pelvis (180° rotated rest axis — matches ambient NPC 0x1EB9238F686A8FFC!)
    // 2: SKEL_Spine_Root (child of ROOT, sibling of Pelvis like GTA VI)
    // 3: SKEL_Spine0
    // 4: EXTRA_UNMAPPED_SPINE (extra intermediate chain bone with stale 45° idle twist!)
    // 5: SKEL_Spine1
    // 6: SKEL_Spine2
    // 7: SKEL_Spine3
    // 8: SKEL_Spine4 (Spine5 & Spine6 MISSING — composed into Neck0 & Clavicles!)
    // 9: SKEL_Neck0
    // 10: EXTRA_UNMAPPED_NECK (extra intermediate chain bone with stale 45° idle pitch!)
    // 11: SKEL_Head
    // 12..15: L Arm (Clavicle, UpperArm, Forearm, Hand; +90° rotated rest axes)
    // 16..19: R Arm (Clavicle, UpperArm, Forearm, Hand; -90° rotated rest axes)
    // 20..22: L Leg (Thigh, Calf, Foot)
    // 23..25: R Leg (Thigh, Calf, Foot)
    let parents: Vec<i16> = vec![
        -1, 0, 0, 2, 3, 4, 5, 6, 7, 8, 9, 10, // root/pelvis/spine/head (0..=11)
        8, 12, 13, 14, // L arm (12..=15)
        8, 16, 17, 18, // R arm (16..=19)
        1, 20, 21, // L leg (20..=22)
        1, 23, 24, // R leg (23..=25)
    ];
    let nb = parents.len();
    let s = 0.88f32; // shorter NPC (0.88x Jason)
    let p_bind: Vec<Vec3> = vec![
        [0.0, 0.01 * s, 0.05 * s],
        [0.0, 0.01 * s, 0.05 * s],
        [0.0, 0.01 * s, 0.05 * s],
        [0.0, 0.02 * s, 0.06 * s],
        [0.0, 0.02 * s, 0.09 * s], // extra spine
        [0.0, 0.02 * s, 0.12 * s],
        [0.0, 0.03 * s, 0.18 * s],
        [0.0, 0.05 * s, 0.25 * s],
        [0.0, 0.07 * s, 0.33 * s], // Spine4 (Spine5..6 absent; bend composes into Neck0 & Clavicles)
        [0.0, 0.04 * s, 0.52 * s], // Neck0
        [0.0, 0.01 * s, 0.58 * s], // extra neck
        [0.0, -0.01 * s, 0.65 * s], // Head
        [0.02 * s, 0.01 * s, 0.46 * s],
        [0.19 * s, 0.04 * s, 0.45 * s],
        [0.41 * s, 0.01 * s, 0.26 * s],
        [0.56 * s, -0.14 * s, 0.11 * s],
        [-0.02 * s, 0.01 * s, 0.46 * s],
        [-0.19 * s, 0.04 * s, 0.45 * s],
        [-0.41 * s, 0.01 * s, 0.26 * s],
        [-0.56 * s, -0.14 * s, 0.11 * s],
        [0.09 * s, -0.01 * s, -0.04 * s],
        [0.13 * s, 0.01 * s, -0.48 * s],
        [0.16 * s, 0.06 * s, -0.90 * s],
        [-0.09 * s, -0.01 * s, -0.04 * s],
        [-0.13 * s, 0.01 * s, -0.48 * s],
        [-0.16 * s, 0.06 * s, -0.90 * s],
    ];
    let q_flip180 = quat_from_axis_angle([0.0, 1.0, 0.0], std::f32::consts::PI);
    let q_z180 = [0.0, 0.0, 1.0, 0.0]; // matches GTA VI SKEL_ROOT bind orientation
    let q_arm_l = quat_from_axis_angle([1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2);
    let q_arm_r = quat_from_axis_angle([0.0, 1.0, 0.0], -std::f32::consts::FRAC_PI_2);
    let mut q_bind = vec![q_z180; nb];
    q_bind[1] = q_flip180; // 180°-flipped Pelvis bind axes (like NPC 0x1EB9238F686A8FFC!)
    for b in 12..=15 {
        q_bind[b] = q_arm_l;
    }
    for b in 16..=19 {
        q_bind[b] = q_arm_r;
    }

    let mut pal = [-1i16; PALETTE_LEN];
    pal[PALETTE_IDX_ROOT] = 0;
    pal[PALETTE_IDX_PELVIS] = 1;
    pal[2] = 2; // Spine_Root
    pal[3] = 3; // Spine0
    pal[4] = 5; // Spine1 (skipping extra bone 4!)
    pal[5] = 6; // Spine2
    pal[6] = 7; // Spine3
    pal[7] = 8; // Spine4 (Spine5 & Spine6 absent!)
    pal[10] = 9; // Neck0
    pal[11] = 11; // Head (skipping extra bone 10!)
    pal[12] = 12;
    pal[13] = 13;
    pal[14] = 14;
    pal[15] = 15;
    pal[16] = 16;
    pal[17] = 17;
    pal[18] = 18;
    pal[19] = 19;
    pal[20] = 20;
    pal[21] = 21;
    pal[PALETTE_IDX_L_FOOT] = 22;
    pal[24] = 23;
    pal[25] = 24;
    pal[PALETTE_IDX_R_FOOT] = 25;

    let npc_bind = SkeletonBindModel::build(parents.clone(), q_bind.clone(), p_bind.clone(), pal);
    assert!(npc_bind.is_humanoid());

    // Put NPC into a disturbed idle pose (stale 45° twist on BOTH unmapped extra chain bones 4 & 10!)
    let mut npc_lq = vec![QUAT_IDENTITY; nb];
    let mut npc_lp = vec![[0.0f32; 3]; nb];
    for b in 0..nb {
        let p = parents[b];
        if p < 0 {
            npc_lq[b] = q_bind[b];
            npc_lp[b] = p_bind[b];
        } else {
            let pu = p as usize;
            npc_lq[b] = quat_normalize(quat_mul(quat_conj(q_bind[pu]), q_bind[b]));
            npc_lp[b] = gottwoapples_game::ped::pose::quat_rot_inv(
                q_bind[pu],
                vec3_sub(p_bind[b], p_bind[pu]),
            );
        }
    }
    npc_lq[4] = quat_mul(npc_lq[4], quat_from_axis_angle([0.0, 0.0, 1.0], 0.8)); // stale twist!
    npc_lq[10] = quat_mul(npc_lq[10], quat_from_axis_angle([1.0, 0.0, 0.0], 0.8)); // stale pitch!
    let npc_disturbed = fk_from_local_trs(&parents, &npc_lq, &npc_lp);

    // 1. Retarget real Jason mid-jump onto the synthetic NPC!
    let cap_jump = capture_canonical_pose(
        &j_jump.bind,
        &j_jump.reg_b,
        QUAT_IDENTITY,
        RetargetMode::RestNormalized,
    )
    .expect("capture Jason jump");
    let recon_jump = reconstruct_canonical_rotations(&cap_jump, &npc_bind);
    let npc_posed = apply_reconstructed_pose_pure(&npc_bind, &recon_jump, &npc_disturbed, 1.0);
    assert_retarget_quality(
        "Jason_jump -> Synthetic_NPC",
        &j_jump.bind,
        &j_jump.reg_b,
        &npc_bind,
        &npc_posed,
        10.0,
    );

    // Extra intermediate bones (4 and 10) must have received identity bind deltas (NOT stale 45°)!
    for &(u, p) in &[(4usize, 3usize), (10usize, 9usize)] {
        let actual_local = quat_normalize(quat_mul(quat_conj(npc_posed[p].quat), npc_posed[u].quat));
        let want_bind_local = quat_normalize(quat_mul(quat_conj(q_bind[p]), q_bind[u]));
        let err = quat_angle_deg(actual_local, want_bind_local);
        assert!(
            err < 0.05,
            "extra intermediate bone {u} did not receive identity bind delta (err={err:.2}°)"
        );
    }

    // 2. When Jason is at bind rest, zero NPC bones flip > 90° from NPC rest (actually < 0.05°!).
    let jason_rest: Vec<BoneTransform> = (0..j_stand.bind.total_bones)
        .map(|b| BoneTransform {
            quat: j_stand.bind.q_bind_obj[b],
            pos: j_stand.bind.p_bind_obj[b],
        })
        .collect();
    let cap_rest = capture_canonical_pose(
        &j_stand.bind,
        &jason_rest,
        QUAT_IDENTITY,
        RetargetMode::RestNormalized,
    )
    .expect("capture Jason rest");
    let recon_rest = reconstruct_canonical_rotations(&cap_rest, &npc_bind);
    let npc_at_rest = apply_reconstructed_pose_pure(&npc_bind, &recon_rest, &npc_disturbed, 1.0);
    for b in 0..nb {
        let flip = quat_angle_deg(npc_at_rest[b].quat, q_bind[b]);
        assert!(
            flip < 0.05,
            "NPC bone {b} flipped {flip:.2}° from rest when Jason was at rest"
        );
    }
}

#[test]
fn real_fixture_remapped_clothing_upload_and_live_rigid_attach() {
    use gottwoapples_game::ped::skeleton::resolve_skin_upload_slot;

    // Load real GTA VI 1.0.2.1 Lucia standing & mid-jump fixtures.
    let l_stand = load_fixture("lucia_standing.json");
    let l_jump = load_fixture("lucia_midjump.json");
    let sp3 = l_stand.tag_to_bone["SKEL_Spine3"];
    let pelvis = l_stand.bind.pelvis_bone_idx as usize;

    // Attach 2 clothing parts onto source (mid-jump) & copy (standing):
    // - Part 1 (shirt, 2 bones on Spine3): present on BOTH (matched via `(part, tag)`).
    // - Part 2 (unmatched accessory, 2 bones on Pelvis): ONLY on copy, with a live non-bind
    //   drape offset to verify live rigid-attach (NOT bind freeze).
    let shirt_chain = vec![
        (quat_from_axis_angle([0.0, 1.0, 0.0], 0.12), [0.0, 0.09, -0.02]),
        (quat_from_axis_angle([1.0, 0.0, 0.0], -0.08), [0.0, 0.02, -0.22]),
    ];
    let (src_bind, _src_rest, mut src_live) =
        attach_clothing_parts(&l_jump.bind, &l_jump.reg_b, &[(sp3, shirt_chain.clone())]);

    // Give source shirt live cloth motion during jump.
    let p0 = src_bind.part0_bones;
    let cloth_flutter_q = quat_from_axis_angle([1.0, 0.0, 0.0], 0.48);
    let cloth_flutter_p = [0.03, 0.11, -0.14];
    src_live[p0].quat = quat_normalize(quat_mul(src_live[sp3].quat, cloth_flutter_q));
    src_live[p0].pos = vec3_add(src_live[sp3].pos, quat_rot(src_live[sp3].quat, [0.0, 0.09, -0.02]));
    src_live[p0 + 1].quat = src_live[p0].quat;
    src_live[p0 + 1].pos = vec3_add(src_live[p0].pos, quat_rot(src_live[p0].quat, cloth_flutter_p));

    let acc_chain = vec![
        (quat_from_axis_angle([0.0, 0.0, 1.0], 0.10), [0.14, 0.0, -0.03]),
        (QUAT_IDENTITY, [0.0, 0.0, -0.12]),
    ];
    let (dst_bind, _dst_rest, mut dst_live) = attach_clothing_parts(
        &l_stand.bind,
        &l_stand.reg_b,
        &[(sp3, shirt_chain), (pelvis, acc_chain)],
    );

    // Give copy's unmatched accessory a live drape rotation (55 deg) distinct from bind!
    let live_acc_q = quat_from_axis_angle([0.0, 1.0, 0.0], 0.96);
    let live_acc_p = [0.17, 0.05, -0.06];
    dst_live[p0 + 2].quat = quat_normalize(quat_mul(dst_live[pelvis].quat, live_acc_q));
    dst_live[p0 + 2].pos = vec3_add(dst_live[pelvis].pos, quat_rot(dst_live[pelvis].quat, live_acc_p));
    dst_live[p0 + 3].quat = dst_live[p0 + 2].quat;
    dst_live[p0 + 3].pos = vec3_add(dst_live[p0 + 2].pos, quat_rot(dst_live[p0 + 2].quat, [0.0, 0.0, -0.12]));

    let mut src_tags = vec![0u32; src_bind.total_bones];
    src_tags[p0] = 0xAABB_0001;
    src_tags[p0 + 1] = 0xAABB_0002;
    let mut dst_tags = vec![0u32; dst_bind.total_bones];
    dst_tags[p0] = 0xAABB_0001;
    dst_tags[p0 + 1] = 0xAABB_0002;
    dst_tags[p0 + 2] = 0xCCDD_0001;
    dst_tags[p0 + 3] = 0xCCDD_0002;

    let cmap = build_clothing_bone_map(&src_bind, &dst_bind, Some(&src_tags), Some(&dst_tags));
    assert_eq!(cmap.matched_parts, 1);
    assert_eq!(cmap.copied_clothing_bones, 2);
    assert_eq!(cmap.rigid_clothing_bones, 2);

    let src_valid = vec![true; src_live.len()];
    let mut frame = LocalPoseFrame::default();
    assert!(capture_exact_local_pose_for_dst_into(
        &src_bind,
        &dst_bind,
        Some(&cmap),
        &src_live,
        &src_valid,
        QUAT_IDENTITY,
        &mut frame,
    ));
    let posed = apply_exact_local_pose_pure(&dst_bind, &frame, &dst_live, 1.0);

    // Simulate a `LOD_ORIG` / `MP_ORIG` remapped clothing skin upload (`remap` + `fallback_base`).
    let nb = dst_bind.total_bones;
    let mut map_base: Vec<i16> = (0..nb as i16).collect();
    let mut fallback_base: Vec<i16> = (0..nb as i16).collect();
    // Collapse bone `p0 + 3` onto `p0 + 2` via `fallback_base` like RAGE LOD culling does.
    map_base[p0 + 3] = -1;
    fallback_base[p0 + 3] = (p0 + 2) as i16;

    let remap = [sp3, p0, p0 + 1, p0 + 2, p0 + 3];
    for &b in &remap {
        let (res_b, slot) =
            resolve_skin_upload_slot(&map_base, &fallback_base, b, nb).expect("resolved slot");
        assert_eq!(res_b, slot);
        if b == p0 || b == p0 + 1 {
            // Matched shirt copies source local TRS 1:1.
            assert!(quat_angle_deg(posed[slot].quat, src_live[b].quat) < 0.1);
            assert!(vec3_dist(posed[slot].pos, src_live[b].pos) < 0.002);
        } else if b == p0 + 2 || b == p0 + 3 {
            // Unmatched accessory (and its collapsed child) follows posed Pelvis from LIVE pose!
            let want_q = quat_normalize(quat_mul(posed[pelvis].quat, live_acc_q));
            let want_p = vec3_add(posed[pelvis].pos, quat_rot(posed[pelvis].quat, live_acc_p));
            assert!(quat_angle_deg(posed[slot].quat, want_q) < 0.1);
            assert!(vec3_dist(posed[slot].pos, want_p) < 0.002);
        }
    }
}

#[test]
fn real_fixtures_sparse_part0_bone_set_encodes_and_reproduces_midjump_with_live_clothing() {
    use gottwoapples_game::ped::pose::{
        MAX_NETWORK_PART0_BONES, Part0BoneSet, capture_part0_sparse_rotations_into,
        decode_part0_sparse_into_local_pose, pack_quat_48, unpack_quat_48,
    };

    for (stand_name, jump_name) in [
        ("jason_standing.json", "jason_midjump.json"),
        ("lucia_standing.json", "lucia_midjump.json"),
    ] {
        let stand = load_fixture(stand_name);
        let jump = load_fixture(jump_name);

        let bone_set = Part0BoneSet::from_bind(&jump.bind);
        let bone_set_dst = Part0BoneSet::from_bind(&stand.bind);
        assert_eq!(
            bone_set.bone_set_id, bone_set_dst.bone_set_id,
            "{stand_name}: sender and receiver must agree on bone_set_id"
        );
        assert!(bone_set.bone_set_id >= 2, "must not collide with 0 or palette v1");
        assert!(bone_set.bone_indices.len() <= MAX_NETWORK_PART0_BONES);
        assert!(
            bone_set.bone_indices.len() >= 100,
            "{stand_name}: expected rich sparse part0 set, got {}",
            bone_set.bone_indices.len()
        );
        // Strictly ascending and ancestor-closed.
        for w in bone_set.bone_indices.windows(2) {
            assert!(w[0] < w[1]);
        }
        for &b in &bone_set.bone_indices {
            let p = jump.bind.parents[b as usize];
            if p >= 0 && (p as usize) < jump.bind.part0_bones {
                assert!(
                    bone_set.bone_indices.binary_search(&(p as u16)).is_ok(),
                    "bone {b}'s parent {p} missing from ancestor-closed set"
                );
            }
        }
        // Every mapped canonical palette bone must be in the sparse set.
        for &pb in &jump.bind.palette_bone_idx {
            if pb >= 0 && (pb as usize) < jump.bind.part0_bones {
                assert!(bone_set.bone_indices.binary_search(&(pb as u16)).is_ok());
            }
        }

        // Capture sparse part0 rotations from midjump dump + simulate 48-bit wire quantization.
        let src_valid = vec![true; jump.reg_b.len()];
        let mut wire_bones = Vec::new();
        let (pelvis_bind_z_mm, pelvis_delta_m, root_quat) = capture_part0_sparse_rotations_into(
            &jump.bind,
            &bone_set,
            &jump.reg_b,
            &src_valid,
            QUAT_IDENTITY,
            &mut wire_bones,
        )
        .expect("capture sparse part0");
        assert!(pelvis_bind_z_mm >= 700 && pelvis_bind_z_mm <= 1300);
        assert!(pelvis_delta_m[2] > 0.25, "{jump_name}: midjump pelvis Z delta should be > 0.25 m");

        // Round-trip every bone quaternion through 48-bit smallest-three quantization.
        let quantized: Vec<(u16, Quat)> = wire_bones
            .iter()
            .map(|&(idx, q)| (idx, unpack_quat_48(pack_quat_48(q))))
            .collect();
        let q_root = unpack_quat_48(pack_quat_48(root_quat));

        // Attach reordered clothing parts onto standing copy (NO tags -> LIVE-relative reattach!).
        let sp3 = stand.tag_to_bone["SKEL_Spine3"];
        let pelvis = stand.bind.pelvis_bone_idx as usize;
        let shirt_chain = vec![
            (quat_from_axis_angle([0.0, 1.0, 0.0], 0.22), [0.0, 0.11, -0.02]),
            (quat_from_axis_angle([1.0, 0.0, 0.0], -0.14), [0.0, 0.02, -0.22]),
        ];
        let shorts_chain = vec![
            (quat_from_axis_angle([0.0, 0.0, 1.0], -0.18), [0.09, 0.01, -0.05]),
            (QUAT_IDENTITY, [0.0, 0.0, -0.20]),
        ];
        let (dst_bind, _dst_rest, dst_live) = attach_clothing_parts(
            &stand.bind,
            &stand.reg_b,
            &[(sp3, shirt_chain), (pelvis, shorts_chain)],
        );

        let mut frame = LocalPoseFrame::default();
        assert!(decode_part0_sparse_into_local_pose(
            &dst_bind,
            pelvis_delta_m,
            q_root,
            true,
            &quantized,
            &mut frame,
        ));
        let applied = apply_exact_local_pose_pure(&dst_bind, &frame, &dst_live, 1.0);

        // Verify ALL 30 core palette bones reproduce real mid-jump orientation & position!
        for k in 0..30 {
            let b_raw = jump.bind.palette_bone_idx[k];
            if b_raw < 0 {
                continue;
            }
            let b = b_raw as usize;
            let q_err = quat_angle_deg(applied[b].quat, jump.reg_b[b].quat);
            let p_err = vec3_dist(applied[b].pos, jump.reg_b[b].pos);
            assert!(
                q_err < 0.15,
                "{stand_name}->{jump_name} core bone {} ({b}) quat err {q_err:.3}°",
                POSE_PALETTE_V1[k].name
            );
            // Anatomical body bones (k < 28) stay within 2 cm; prop-helper bones (`PH_{L,R}_Hand`,
            // k = 28..30) have small clip-animated local translation (~3–4 cm between idle & jump)
            // because the wire transmits rotations + pelvis_delta.
            let max_pos_err = if k < 28 { 0.02 } else { 0.06 };
            assert!(
                p_err < max_pos_err,
                "{stand_name}->{jump_name} core bone {} ({b}) pos err {p_err:.4} m (limit {max_pos_err:.2} m)",
                POSE_PALETTE_V1[k].name
            );
        }

        // Verify clothing bones (shirt on Spine3, shorts on Pelvis) preserved exact LIVE-relative
        // attachment under their overridden parents (zero offset/rotation drift!).
        let p0 = dst_bind.part0_bones;
        for &(d, attach) in &[(p0, sp3), (p0 + 1, sp3), (p0 + 2, pelvis), (p0 + 3, pelvis)] {
            let delta_q = quat_mul(applied[attach].quat, quat_conj(dst_live[attach].quat));
            let want_q = quat_normalize(quat_mul(delta_q, dst_live[d].quat));
            let want_p = vec3_add(
                applied[attach].pos,
                quat_rot(delta_q, vec3_sub(dst_live[d].pos, dst_live[attach].pos)),
            );
            assert!(quat_angle_deg(applied[d].quat, want_q) < 0.05);
            assert!(vec3_dist(applied[d].pos, want_p) < 0.001);
        }
    }
}
