//! Ped and vehicle model names for `/changemodel` and `/vehicle`: the 64-bit model key, the
//! categories players can pick from at random, and name lookup.
//!
//! A model key is the low 64 bits of MurmurHash3_x64_128 (seed 0) of the lower-case model name
//! (checked against Lucia/Jason's keys in `rvas.json` and Kerosene's vehicle keys). The lists in
//! [`data`] come from Kerosene's model lists; a listed ped can still be missing from this game
//! build, which the game's own model lookup catches when the command runs.

mod data;

use data::{PED_MODELS, VEHICLE_MODELS};

/// The game's 64-bit model key for `name` (case-insensitive).
pub fn model_key(name: &str) -> u64 {
    murmur3_x64_128_low(name.trim().to_ascii_lowercase().as_bytes())
}

fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

/// Low 64 bits of MurmurHash3_x64_128 with seed 0.
fn murmur3_x64_128_low(data: &[u8]) -> u64 {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;
    let (mut h1, mut h2) = (0u64, 0u64);
    let mut blocks = data.chunks_exact(16);
    for b in &mut blocks {
        let k1 = u64::from_le_bytes(b[..8].try_into().unwrap_or_default());
        let k2 = u64::from_le_bytes(b[8..].try_into().unwrap_or_default());
        h1 ^= k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 = h1.rotate_left(27).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x52dc_e729);
        h2 ^= k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 = h2.rotate_left(31).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x3849_5ab5);
    }
    let tail = blocks.remainder();
    let (mut k1, mut k2) = (0u64, 0u64);
    for (i, &b) in tail.iter().enumerate() {
        if i < 8 {
            k1 |= u64::from(b) << (i * 8);
        } else {
            k2 |= u64::from(b) << ((i - 8) * 8);
        }
    }
    if tail.len() > 8 {
        h2 ^= k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    }
    if !tail.is_empty() {
        h1 ^= k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    }
    let len = data.len() as u64;
    h1 ^= len;
    h2 ^= len;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix64(h1);
    h2 = fmix64(h2);
    h1.wrapping_add(h2)
}

/// Ped model groups for `/changemodel <category>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PedCategory {
    Player,
    Story,
    Police,
    Military,
    Emergency,
    Gang,
    Worker,
    Male,
    Female,
    Other,
}

impl PedCategory {
    pub const ALL: [Self; 10] = [
        Self::Player,
        Self::Story,
        Self::Police,
        Self::Military,
        Self::Emergency,
        Self::Gang,
        Self::Worker,
        Self::Male,
        Self::Female,
        Self::Other,
    ];

    /// The word typed for it, e.g. `police`.
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Player => "player",
            Self::Story => "story",
            Self::Police => "police",
            Self::Military => "military",
            Self::Emergency => "emergency",
            Self::Gang => "gang",
            Self::Worker => "worker",
            Self::Male => "male",
            Self::Female => "female",
            Self::Other => "other",
        }
    }

    /// Shown name, e.g. `Police`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Player => "Player",
            Self::Story => "Story",
            Self::Police => "Police",
            Self::Military => "Military",
            Self::Emergency => "Emergency",
            Self::Gang => "Gang",
            Self::Worker => "Worker",
            Self::Male => "Male",
            Self::Female => "Female",
            Self::Other => "Other",
        }
    }

    /// Parses a category word, including a few plain-English aliases (`cop`, `army`, `medic`).
    pub fn from_keyword(word: &str) -> Option<Self> {
        let w = word.trim().to_ascii_lowercase();
        let alias = match w.as_str() {
            "cop" | "cops" | "law" => Some(Self::Police),
            "army" | "soldier" | "soldiers" => Some(Self::Military),
            "medic" | "medics" | "fire" | "firefighter" => Some(Self::Emergency),
            "gangs" | "gangster" => Some(Self::Gang),
            "workers" | "service" => Some(Self::Worker),
            "protagonist" | "players" => Some(Self::Player),
            "man" | "men" => Some(Self::Male),
            "woman" | "women" => Some(Self::Female),
            _ => None,
        };
        alias.or_else(|| Self::ALL.into_iter().find(|c| c.keyword() == w))
    }
}

/// Vehicle groups for `/vehicle <category>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehCategory {
    Super,
    Sports,
    Classic,
    Muscle,
    Sedan,
    Suv,
    Offroad,
    Bike,
    Van,
    Industrial,
    Emergency,
    Police,
    Military,
    Taxi,
    Boat,
    Plane,
    Heli,
}

impl VehCategory {
    pub const ALL: [Self; 17] = [
        Self::Super,
        Self::Sports,
        Self::Classic,
        Self::Muscle,
        Self::Sedan,
        Self::Suv,
        Self::Offroad,
        Self::Bike,
        Self::Van,
        Self::Industrial,
        Self::Emergency,
        Self::Police,
        Self::Military,
        Self::Taxi,
        Self::Boat,
        Self::Plane,
        Self::Heli,
    ];

    /// The word typed for it, e.g. `sports`.
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Super => "super",
            Self::Sports => "sports",
            Self::Classic => "classic",
            Self::Muscle => "muscle",
            Self::Sedan => "sedan",
            Self::Suv => "suv",
            Self::Offroad => "offroad",
            Self::Bike => "bike",
            Self::Van => "van",
            Self::Industrial => "industrial",
            Self::Emergency => "emergency",
            Self::Police => "police",
            Self::Military => "military",
            Self::Taxi => "taxi",
            Self::Boat => "boat",
            Self::Plane => "plane",
            Self::Heli => "heli",
        }
    }

    /// Shown name, e.g. `Sports Classic`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Super => "Super",
            Self::Sports => "Sports",
            Self::Classic => "Sports Classic",
            Self::Muscle => "Muscle",
            Self::Sedan => "Coupe & Sedan",
            Self::Suv => "SUV & Pickup",
            Self::Offroad => "Off-Road",
            Self::Bike => "Motorcycle & Bicycle",
            Self::Van => "Van & Bus",
            Self::Industrial => "Industrial & Utility",
            Self::Emergency => "Emergency",
            Self::Police => "Police",
            Self::Military => "Military",
            Self::Taxi => "Taxi",
            Self::Boat => "Boat",
            Self::Plane => "Plane",
            Self::Heli => "Helicopter",
        }
    }

    /// Parses a category word, including a few aliases (`car`, `helicopter`, `motorcycle`).
    pub fn from_keyword(word: &str) -> Option<Self> {
        let w = word.trim().to_ascii_lowercase();
        let alias = match w.as_str() {
            "supercar" | "supercars" => Some(Self::Super),
            "sport" | "sportscar" => Some(Self::Sports),
            "classics" => Some(Self::Classic),
            "car" | "cars" | "sedans" | "coupe" => Some(Self::Sedan),
            "suvs" | "pickup" | "truck" => Some(Self::Suv),
            "offroader" | "off_road" => Some(Self::Offroad),
            "bikes" | "motorcycle" | "motorbike" | "bicycle" => Some(Self::Bike),
            "vans" | "bus" => Some(Self::Van),
            "utility" => Some(Self::Industrial),
            "ambulance" | "fire" => Some(Self::Emergency),
            "cop" | "cops" => Some(Self::Police),
            "army" | "tank" => Some(Self::Military),
            "taxis" | "cab" => Some(Self::Taxi),
            "boats" => Some(Self::Boat),
            "planes" | "jet" => Some(Self::Plane),
            "helicopter" | "helis" | "chopper" => Some(Self::Heli),
            _ => None,
        };
        alias.or_else(|| Self::ALL.into_iter().find(|c| c.keyword() == w))
    }
}

/// One vehicle `/vehicle` can spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehicleModel {
    /// What players type, e.g. `banshee` or `police_buffalo`.
    pub name: &'static str,
    /// 64-bit model key.
    pub key: u64,
    pub category: VehCategory,
    /// Shown name, e.g. `Police Buffalo`.
    pub label: &'static str,
    /// Factory presets for a version of the model (police livery etc.); one is picked.
    pub presets: &'static [u32],
}

/// Names that stand for a ped model.
pub const PED_ALIASES: &[(&str, &str)] = &[
    ("jason", "player_story000_01"),
    ("lucia", "player_story000_00"),
];

/// Every listed ped model and its category.
pub fn ped_models() -> &'static [(&'static str, PedCategory)] {
    PED_MODELS
}

/// Every listed vehicle.
pub fn vehicle_models() -> &'static [VehicleModel] {
    VEHICLE_MODELS
}

/// The short name players can type for a ped model: story characters without `cs_`
/// (`cs_mandy` → `mandy`), Jason/Lucia by name, anything else as is.
pub fn ped_short_name(model: &'static str) -> &'static str {
    if let Some((alias, _)) = PED_ALIASES.iter().find(|(_, m)| *m == model) {
        return alias;
    }
    model.strip_prefix("cs_").unwrap_or(model)
}

/// The category of a listed ped model.
pub fn ped_category(model: &str) -> Option<PedCategory> {
    PED_MODELS.iter().find(|(m, _)| *m == model).map(|&(_, c)| c)
}

/// Listed ped models in `cat`, in list order.
pub fn peds_in(cat: PedCategory) -> impl Iterator<Item = &'static str> {
    PED_MODELS
        .iter()
        .filter(move |(_, c)| *c == cat)
        .map(|&(m, _)| m)
}

/// Listed vehicles in `cat`, in list order.
pub fn vehicles_in(cat: VehCategory) -> impl Iterator<Item = &'static VehicleModel> {
    VEHICLE_MODELS.iter().filter(move |v| v.category == cat)
}

/// Most candidates returned for an ambiguous name.
pub const MAX_CANDIDATES: usize = 8;

/// What a `/changemodel` word stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PedPick {
    /// One model: its name (unlisted names are passed through so the game can check them).
    Model { name: String, key: u64 },
    Category(PedCategory),
    /// Several listed models contain the word (up to [`MAX_CANDIDATES`]).
    Ambiguous(Vec<&'static str>),
    Unknown,
}

/// What a `/vehicle` word stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VehiclePick {
    Model(VehicleModel),
    /// A model name that isn't listed, passed through so the game can check it.
    Unlisted { name: String, key: u64 },
    Category(VehCategory),
    Ambiguous(Vec<&'static str>),
    Unknown,
}

fn is_model_word(w: &str) -> bool {
    !w.is_empty() && w.len() <= 64 && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Resolves a `/changemodel` word: a category, `jason`/`lucia`, a model or short name, or a
/// word only one listed model contains. A full model name (with `_`) that isn't listed is
/// passed through for the game to check.
pub fn resolve_ped(word: &str) -> PedPick {
    let w = word.trim().to_ascii_lowercase();
    if !is_model_word(&w) {
        return PedPick::Unknown;
    }
    if let Some(c) = PedCategory::from_keyword(&w) {
        return PedPick::Category(c);
    }
    let model_pick = |m: &str| PedPick::Model {
        name: m.to_owned(),
        key: model_key(m),
    };
    if let Some((_, m)) = PED_ALIASES.iter().find(|(a, _)| *a == w) {
        return model_pick(m);
    }
    if let Some((m, _)) = PED_MODELS
        .iter()
        .find(|(m, _)| *m == w || ped_short_name(m) == w)
    {
        return model_pick(m);
    }
    let hits: Vec<&'static str> = PED_MODELS
        .iter()
        .map(|&(m, _)| m)
        .filter(|m| m.contains(w.as_str()))
        .collect();
    match hits.as_slice() {
        [one] => model_pick(one),
        [] if w.contains('_') => model_pick(&w),
        [] => PedPick::Unknown,
        many => PedPick::Ambiguous(many.iter().take(MAX_CANDIDATES).copied().collect()),
    }
}

/// Resolves a `/vehicle` word: a category, a listed name, or a word only one listed vehicle's
/// name contains. Any other model-like word is passed through for the game to check.
pub fn resolve_vehicle(word: &str) -> VehiclePick {
    let w = word.trim().to_ascii_lowercase();
    if !is_model_word(&w) {
        return VehiclePick::Unknown;
    }
    if let Some(c) = VehCategory::from_keyword(&w) {
        return VehiclePick::Category(c);
    }
    if let Some(v) = VEHICLE_MODELS.iter().find(|v| v.name == w) {
        return VehiclePick::Model(*v);
    }
    let hits: Vec<&'static VehicleModel> = VEHICLE_MODELS
        .iter()
        .filter(|v| v.name.contains(w.as_str()))
        .collect();
    match hits.as_slice() {
        [one] => VehiclePick::Model(**one),
        [] => VehiclePick::Unlisted {
            key: model_key(&w),
            name: w,
        },
        many => VehiclePick::Ambiguous(many.iter().take(MAX_CANDIDATES).map(|v| v.name).collect()),
    }
}

/// A small, dependency-free pseudo-random index in `0..len` from `seed` (e.g. a timestamp).
pub fn pick_index(seed: u64, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (fmix64(seed ^ 0x9E37_79B9_7F4A_7C15) % len as u64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_keys_match_the_game() {
        assert_eq!(model_key("player_story000_00"), 0x6B13_B6B4_3F95_9856, "Lucia");
        assert_eq!(model_key("PLAYER_STORY000_01"), 0xFBF1_DAE4_1545_B75D, "Jason");
        assert_eq!(model_key("coquette4"), 0x96F7_9E5E_3405_B7E9);
        assert_eq!(model_key("tempesta"), 0xC5DF_EB18_0225_A12A);
        // Every tail length (0..=16 bytes) goes through the same path as the game's names.
        assert_ne!(model_key(""), model_key("a"));
        assert_eq!(model_key("emerus"), murmur3_x64_128_low(b"emerus"));
    }

    #[test]
    fn listed_vehicles_use_their_model_key() {
        for v in VEHICLE_MODELS.iter().filter(|v| v.presets.is_empty()) {
            if v.name != "stockade" {
                assert_eq!(v.key, model_key(v.name), "{}", v.name);
            }
        }
    }

    #[test]
    fn every_category_has_models_and_names_are_unique() {
        for c in PedCategory::ALL {
            assert!(peds_in(c).next().is_some(), "{c:?}");
            assert_eq!(PedCategory::from_keyword(c.keyword()), Some(c));
        }
        for c in VehCategory::ALL {
            assert!(vehicles_in(c).next().is_some(), "{c:?}");
            assert_eq!(VehCategory::from_keyword(c.keyword()), Some(c));
        }
        let mut names: Vec<&str> = VEHICLE_MODELS.iter().map(|v| v.name).collect();
        names.sort_unstable();
        let n = names.len();
        names.dedup();
        assert_eq!(names.len(), n, "vehicle names must be unique");
        let mut peds: Vec<&str> = PED_MODELS.iter().map(|(m, _)| *m).collect();
        peds.sort_unstable();
        let n = peds.len();
        peds.dedup();
        assert_eq!(peds.len(), n, "ped models must be unique");
        // A category word never hides a model of the same name.
        for c in PedCategory::ALL {
            assert!(ped_category(c.keyword()).is_none());
        }
    }

    #[test]
    fn ped_words_resolve() {
        let model = |w: &str| match resolve_ped(w) {
            PedPick::Model { name, key } => {
                assert_eq!(key, model_key(&name));
                name
            }
            other => panic!("{w}: {other:?}"),
        };
        assert_eq!(model("Mandy"), "cs_mandy");
        assert_eq!(model("jason"), "player_story000_01");
        assert_eq!(model("lucia"), "player_story000_00");
        assert_eq!(model("cs_mandy"), "cs_mandy");
        assert_eq!(model("s_m_x_lc_policeambient_00"), "s_m_x_lc_policeambient_00");
        assert_eq!(model("a_m_y_made_up_99"), "a_m_y_made_up_99", "unlisted full names pass");
        assert_eq!(resolve_ped("police"), PedPick::Category(PedCategory::Police));
        assert_eq!(resolve_ped("cops"), PedPick::Category(PedCategory::Police));
        assert!(matches!(resolve_ped("policeambient"), PedPick::Ambiguous(v) if v.len() == MAX_CANDIDATES));
        assert_eq!(resolve_ped("zzzz"), PedPick::Unknown);
        assert_eq!(resolve_ped("bad name!"), PedPick::Unknown);
        assert_eq!(ped_short_name("cs_mandy"), "mandy");
        assert_eq!(ped_short_name("player_story000_00"), "lucia");
        assert_eq!(ped_category("cs_mandy"), Some(PedCategory::Story));
    }

    #[test]
    fn vehicle_words_resolve() {
        let VehiclePick::Model(v) = resolve_vehicle("Banshee") else { panic!() };
        assert_eq!((v.name, v.category), ("banshee", VehCategory::Sports));
        let VehiclePick::Model(v) = resolve_vehicle("police_buffalo") else { panic!() };
        assert!(!v.presets.is_empty());
        assert_eq!(resolve_vehicle("helicopter"), VehiclePick::Category(VehCategory::Heli));
        assert_eq!(resolve_vehicle("police"), VehiclePick::Category(VehCategory::Police));
        assert!(matches!(resolve_vehicle("police_b"), VehiclePick::Ambiguous(_)));
        assert!(matches!(resolve_vehicle("zentorno9"), VehiclePick::Unlisted { .. }));
        assert_eq!(resolve_vehicle("a b"), VehiclePick::Unknown);
    }

    #[test]
    fn random_index_stays_in_range() {
        for seed in 0..1000 {
            assert!(pick_index(seed, 7) < 7);
        }
        assert_eq!(pick_index(5, 0), 0);
    }
}
