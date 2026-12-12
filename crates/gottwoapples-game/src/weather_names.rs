// SPDX-License-Identifier: GPL-3.0-or-later
//! Weather type names for `/weather`, matched against the game's live weather table.
//!
//! `g_Weather` holds an array of weather types (stride `0x38`, at `+weather_types_ptr_off`), each
//! starting with the lowercase Jenkins (joaat) hash of its name. The table index is the ID that
//! `env::set_weather_persist` takes. Names are looked up by hash at run time, so they keep
//! working if a game update moves the IDs. See `docs/research/weather-types.md` for the table.

/// Every known weather type: `(name, label)`, in the order of the Xbox Series 1.0.2.1 table
/// (the comment is the ID there). `am_*` are the live weathers, with `_w`/`_sp`/`_su`/`_au`
/// seasonal copies and `am_mission_*` mission weathers; the rest are the classic base types.
pub const WEATHER_TYPES: &[(&str, &str)] = &[
    ("highpressure", "Highpressure"), // 0
    ("sunny", "Sunny"), // 1
    ("misty", "Misty"), // 2
    ("fog", "Fog"), // 3
    ("clouds", "Clouds"), // 4
    ("overcast", "Overcast"), // 5
    ("overcastdark", "Dark Overcast"), // 6
    ("drizzle", "Drizzle"), // 7
    ("rain", "Rain"), // 8
    ("thunder", "Thunder"), // 9
    ("thunderstorm", "Thunderstorm"), // 10
    ("hurricane", "Hurricane"), // 11
    ("shower", "Shower"), // 12
    ("hail", "Hail"), // 13
    ("sandstorm", "Sandstorm"), // 14
    ("am_overcast_light", "Light Overcast"), // 16
    ("am_highpressure", "High Pressure"), // 17
    ("am_highpressure_cool", "High Pressure, Cool"), // 18
    ("am_clear", "Clear"), // 19
    ("am_clear_cool", "Clear, Cool"), // 20
    ("am_sunny", "Sunny"), // 21
    ("am_misty", "Misty"), // 22
    ("am_patchymist", "Patchy Mist"), // 23
    ("am_fog", "Fog"), // 24
    ("am_veryfoggy", "Thick Fog"), // 25
    ("am_scattered_clouds", "Scattered Clouds"), // 26
    ("am_clouds", "Cloudy"), // 27
    ("am_mixed", "Mixed Clouds"), // 28
    ("am_mixed_heavy", "Heavy Clouds"), // 29
    ("am_overcast_bright", "Bright Overcast"), // 30
    ("am_overcast", "Overcast"), // 31
    ("am_haze", "Haze"), // 32
    ("am_haze_cool", "Haze, Cool"), // 33
    ("am_veryhaze", "Heavy Haze"), // 34
    ("am_heavyrain", "Heavy Rain"), // 35
    ("am_rain", "Rain"), // 36
    ("am_shower", "Showers"), // 37
    ("am_heavyshowera", "Heavy Showers"), // 38
    ("am_heavyshowerb", "Heavy Showers 2"), // 39
    ("am_drizzle", "Drizzle"), // 40
    ("am_thunder", "Thunder"), // 41
    ("am_thunder_lightning", "Thunder and Lightning"), // 42
    ("am_thunder_storm", "Thunderstorm"), // 43
    ("am_tropical_storm", "Tropical Storm"), // 44
    ("am_hurricane", "Hurricane"), // 45
    ("am_convection", "Storm Clouds Building"), // 46
    ("am_seafog", "Sea Fog"), // 47
    ("am_highpressure_w", "High Pressure (winter)"), // 48
    ("am_highpressure_cooln_w", "High Pressure, Cool Nights"), // 49
    ("am_clear_w", "Clear (winter)"), // 50
    ("am_clear_cooln_w", "Clear, Cool Nights"), // 51
    ("am_sunny_w", "Sunny (winter)"), // 52
    ("am_mixed_w", "Mixed Clouds (winter)"), // 53
    ("am_misty_w", "Misty (winter)"), // 54
    ("am_patchymist_w", "Patchy Mist (winter)"), // 55
    ("am_fog_w", "Fog (winter)"), // 56
    ("am_veryfoggy_w", "Thick Fog (winter)"), // 57
    ("am_overcast_bright_w", "Bright Overcast (winter)"), // 58
    ("am_scattered_clouds_w", "Scattered Clouds (winter)"), // 59
    ("am_drizzle_w", "Drizzle (winter)"), // 60
    ("am_shower_w", "Showers (winter)"), // 61
    ("am_convection_w", "Storm Clouds Building (winter)"), // 62
    ("am_seafog_w", "Sea Fog (winter)"), // 63
    ("am_highpressure_sp", "High Pressure (spring)"), // 64
    ("am_highpressure_cooln_sp", "High Pressure, Cool (spring)"), // 65
    ("am_clear_sp", "Clear (spring)"), // 66
    ("am_sunny_sp", "Sunny (spring)"), // 67
    ("am_scattered_clouds_sp", "Scattered Clouds (spring)"), // 68
    ("am_mixed_sp", "Mixed Clouds (spring)"), // 69
    ("am_overcast_bright_sp", "Bright Overcast (spring)"), // 70
    ("am_clouds_sp", "Cloudy (spring)"), // 71
    ("am_drizzle_sp", "Drizzle (spring)"), // 72
    ("am_rain_sp", "Rain (spring)"), // 73
    ("am_heavyrain_sp", "Heavy Rain (spring)"), // 74
    ("am_shower_sp", "Showers (spring)"), // 75
    ("am_shower_clear_sp", "Showers, Clearing"), // 76
    ("am_shower_mixed_sp", "Showers, Mixed Clouds"), // 77
    ("am_shower_mixedh_sp", "Showers, Heavy Clouds"), // 78
    ("am_shower_thin_sp", "Showers, Thin Clouds"), // 79
    ("am_shower_thick_sp", "Showers, Thick Clouds"), // 80
    ("am_convection_sp", "Storm Clouds Building (spring)"), // 81
    ("am_misty_sp", "Misty (spring)"), // 82
    ("am_patchymist_sp", "Patchy Mist (spring)"), // 83
    ("am_fog_sp", "Fog (spring)"), // 84
    ("am_veryfoggy_sp", "Thick Fog (spring)"), // 85
    ("am_seafog_sp", "Sea Fog (spring)"), // 86
    ("am_highpressure_su", "High Pressure (summer)"), // 87
    ("am_clear_su", "Clear (summer)"), // 88
    ("am_sunny_su", "Sunny (summer)"), // 89
    ("am_clear_cool_su", "Clear, Cool (summer)"), // 90
    ("am_scattered_clouds_su", "Scattered Clouds (summer)"), // 91
    ("am_scattered_cool_clouds_su", "Scattered Clouds, Cool"), // 92
    ("am_clouds_su", "Cloudy (summer)"), // 93
    ("am_haze_su", "Haze (summer)"), // 94
    ("am_haze_cool_su", "Haze, Cool (summer)"), // 95
    ("am_veryhaze_su", "Heavy Haze (summer)"), // 96
    ("am_mixed_su", "Mixed Clouds (summer)"), // 97
    ("am_mixed_cool_su", "Mixed Clouds, Cool"), // 98
    ("am_mixed_heavy_su", "Heavy Clouds (summer)"), // 99
    ("am_overcast_bright_su", "Bright Overcast (summer)"), // 100
    ("am_overcast_bright_cool_su", "Bright Overcast, Cool"), // 101
    ("am_overcast_su", "Overcast (summer)"), // 102
    ("am_rain_su", "Rain (summer)"), // 103
    ("am_heavyrain_su", "Heavy Rain (summer)"), // 104
    ("am_shower_su", "Showers (summer)"), // 105
    ("am_shower_clear_su", "Shower Clear (summer)"), // 106
    ("am_shower_mixed_su", "Shower Mixed (summer)"), // 107
    ("am_shower_mixedh_su", "Shower Mixedh (summer)"), // 108
    ("am_shower_thin_su", "Shower Thin (summer)"), // 109
    ("am_shower_thick_su", "Shower Thick (summer)"), // 110
    ("am_heavyshowera_su", "Heavy Showers (summer)"), // 111
    ("am_heavyshowerb_su", "Heavy Showers 2 (summer)"), // 112
    ("am_drizzle_su", "Drizzle (summer)"), // 113
    ("am_thunder_su", "Thunder (summer)"), // 114
    ("am_thunder_thick_su", "Thunder, Thick Clouds"), // 115
    ("am_thunder_lightning_su", "Thunder and Lightning (summer)"), // 116
    ("am_thunder_storm_su", "Thunderstorm (summer)"), // 117
    ("am_tropical_storm_su", "Tropical Storm (summer)"), // 118
    ("am_convection_su", "Storm Clouds Building (summer)"), // 119
    ("am_highpressure_au", "High Pressure (autumn)"), // 120
    ("am_clear_au", "Clear (autumn)"), // 121
    ("am_clear_cool_au", "Clear, Cool (autumn)"), // 122
    ("am_sunny_au", "Sunny (autumn)"), // 123
    ("am_scattered_clouds_au", "Scattered Clouds (autumn)"), // 124
    ("am_scattered_clouds_cool_au", "Scattered Clouds Cool (autumn)"), // 125
    ("am_clouds_au", "Cloudy (autumn)"), // 126
    ("am_mixed_au", "Mixed Clouds (autumn)"), // 127
    ("am_mixed_heavy_au", "Heavy Clouds (autumn)"), // 128
    ("am_haze_au", "Haze (autumn)"), // 129
    ("am_overcast_bright_au", "Bright Overcast (autumn)"), // 130
    ("am_overcast_au", "Overcast (autumn)"), // 131
    ("am_rain_au", "Rain (autumn)"), // 132
    ("am_heavyrain_au", "Heavy Rain (autumn)"), // 133
    ("am_shower_au", "Showers (autumn)"), // 134
    ("am_shower_clear_au", "Shower Clear (autumn)"), // 135
    ("am_shower_mixed_au", "Shower Mixed (autumn)"), // 136
    ("am_shower_mixedh_au", "Shower Mixedh (autumn)"), // 137
    ("am_shower_thin_au", "Shower Thin (autumn)"), // 138
    ("am_shower_thick_au", "Shower Thick (autumn)"), // 139
    ("am_heavyshowera_au", "Heavy Showers (autumn)"), // 140
    ("am_heavyshowerb_au", "Heavy Showers 2 (autumn)"), // 141
    ("am_drizzle_au", "Drizzle (autumn)"), // 142
    ("am_thunder_au", "Thunder (autumn)"), // 143
    ("am_thunder_thick_au", "Thunder Thick (autumn)"), // 144
    ("am_thunder_lightning_au", "Thunder and Lightning (autumn)"), // 145
    ("am_thunder_storm_au", "Thunderstorm (autumn)"), // 146
    ("am_tropical_storm_au", "Tropical Storm (autumn)"), // 147
    ("am_hurricane_au", "Hurricane (autumn)"), // 148
    ("am_misty_au", "Misty (autumn)"), // 149
    ("am_patchymist_au", "Patchy Mist (autumn)"), // 150
    ("am_fog_au", "Fog (autumn)"), // 151
    ("am_veryfoggy_au", "Thick Fog (autumn)"), // 152
    ("am_convection_au", "Storm Clouds Building (autumn)"), // 153
    ("am_seafog_au", "Sea Fog (autumn)"), // 154
    ("am_mission_stealsafe", "Steal the Safe"), // 155
    ("am_mission_confront", "Confrontation"), // 156
    ("am_mission_escort", "Escort"), // 157
    ("am_mission_escortmb", "Escort (Miami Beach)"), // 158
    ("am_mission_wheelchair", "Wheelchair"), // 159
    ("am_mission_launchparty", "Launch Party"), // 160
    ("am_mission_penthouse", "Penthouse"), // 161
    ("am_mission_confront02", "Confrontation 2"), // 162
    ("am_mission_confront03", "Confrontation 3"), // 163
    ("am_mission_kidnap", "Kidnap"), // 164
    ("am_mission_keyscookout", "Keys Cookout"), // 165
    ("am_mission_airportfinale", "Airport Finale"), // 166
    ("am_mission_takendeal", "Taken Deal"), // 167
];

/// Short names typed after `/weather`, mapped to weather type names. Seasonal and mission
/// weathers can still be set by their type name (`/weather shower_w`, `/weather am_mission_kidnap`).
pub const WEATHER_KEYWORDS: &[(&str, &str)] = &[
    ("clear", "am_clear"),
    ("clearcool", "am_clear_cool"),
    ("sunny", "am_sunny"),
    ("highpressure", "am_highpressure"),
    ("highpressurecool", "am_highpressure_cool"),
    ("scatteredclouds", "am_scattered_clouds"),
    ("cloudy", "am_clouds"),
    ("mixedclouds", "am_mixed"),
    ("heavyclouds", "am_mixed_heavy"),
    ("lightovercast", "am_overcast_light"),
    ("brightovercast", "am_overcast_bright"),
    ("overcast", "am_overcast"),
    ("haze", "am_haze"),
    ("hazecool", "am_haze_cool"),
    ("heavyhaze", "am_veryhaze"),
    ("misty", "am_misty"),
    ("patchymist", "am_patchymist"),
    ("fog", "am_fog"),
    ("thickfog", "am_veryfoggy"),
    ("seafog", "am_seafog"),
    ("drizzle", "am_drizzle"),
    ("showers", "am_shower"),
    ("heavyshowers", "am_heavyshowera"),
    ("heavyshowers2", "am_heavyshowerb"),
    ("rain", "am_rain"),
    ("heavyrain", "am_heavyrain"),
    ("stormclouds", "am_convection"),
    ("thunder", "am_thunder"),
    ("lightning", "am_thunder_lightning"),
    ("thunderstorm", "am_thunder_storm"),
    ("tropicalstorm", "am_tropical_storm"),
    ("hurricane", "am_hurricane"),
    ("hail", "hail"),
    ("sandstorm", "sandstorm"),
];

/// Lowercase Jenkins one-at-a-time hash, as the game stores weather type names.
pub fn joaat_lower(s: &str) -> u32 {
    let mut h = 0u32;
    for b in s.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Finds the ID of the weather `word` names in `table_hashes` (the live table's name hashes, in
/// ID order): a [`WEATHER_KEYWORDS`] entry, else a type name as typed (`am_` may be left off).
pub fn resolve_weather_id(table_hashes: &[u32], word: &str) -> Option<i32> {
    let w = word.trim().to_ascii_lowercase();
    let tries: Vec<String> = match WEATHER_KEYWORDS.iter().find(|(k, _)| *k == w) {
        Some((_, name)) => vec![(*name).to_owned()],
        None if w.starts_with("am_") => vec![w],
        None => vec![format!("am_{w}"), w],
    };
    tries.iter().find_map(|t| {
        let h = joaat_lower(t);
        table_hashes.iter().position(|&x| x == h).map(|i| i as i32)
    })
}

/// A readable label for a weather name hash (`"Rain"`, `"Rain (winter)"`), if it's a known type.
pub fn label_for_hash(hash: u32) -> Option<&'static str> {
    WEATHER_TYPES
        .iter()
        .find(|(name, _)| joaat_lower(name) == hash)
        .map(|(_, label)| *label)
}

/// The keyword to type for a weather name hash, if it has one (`"rain"` for `am_rain`).
pub fn keyword_for_hash(hash: u32) -> Option<&'static str> {
    WEATHER_KEYWORDS
        .iter()
        .find(|(_, name)| joaat_lower(name) == hash)
        .map(|(k, _)| *k)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Name hashes of the Xbox Series 1.0.2.1 table (IDs 0..=47), from the trainer's live scan.
    const TABLE: [u32; 48] = [
        0xF5A87B65, 0x614A1F91, 0x5974E8E5, 0xD61BDE01, 0x30FDAF5C, 0xBB898D2D, 0x19D4F1D9,
        0x995C7F44, 0x54A69840, 0xB677829F, 0x7C1C4A13, 0x320D0951, 0xE72679D5, 0x75A9E268,
        0xB17F6111, 0xA5285968, 0xCD489A71, 0x631A746F, 0x6014DE95, 0xCF3A0F21, 0x8063D721,
        0x57F53C65, 0x600EB461, 0x9B48E592, 0x9033FF87, 0x6563BA05, 0x4C624F34, 0x744768B7,
        0xE606165B, 0xA3B49346, 0xBCA2F75C, 0x5EBC0DF0, 0x1FE6D881, 0x379A9462, 0x5299CDA2,
        0xC989B7CA, 0x2F55E2BE, 0x45FE30AC, 0x4C70F697, 0x5F161BE1, 0x1A537E25, 0x65579A43,
        0xD3219601, 0xFA4D667F, 0x06695AA4, 0x03653F47, 0xF54C62EE, 0xAEB5CE91,
    ];

    #[test]
    fn hash_matches_the_game() {
        assert_eq!(joaat_lower("rain"), 0x54A69840);
        assert_eq!(joaat_lower("AM_RAIN"), joaat_lower("am_rain"));
    }

    #[test]
    fn keywords_and_type_names_resolve_to_table_ids() {
        let id = |w: &str| resolve_weather_id(&TABLE, w);
        assert_eq!(id("clear"), Some(19));
        assert_eq!(id("rain"), Some(36), "the live am_rain, not the classic rain (8)");
        assert_eq!(id("Thunder"), Some(41));
        assert_eq!(id("thunderstorm"), Some(43));
        assert_eq!(id("tropicalstorm"), Some(44));
        assert_eq!(id("hurricane"), Some(45));
        assert_eq!(id("seafog"), Some(47));
        assert_eq!(id("hail"), Some(13));
        assert_eq!(id("sandstorm"), Some(14));
        assert_eq!(id("am_patchymist"), Some(23), "type names work too");
        assert_eq!(id("convection"), Some(46), "am_ may be left off");
        assert_eq!(id("overcastdark"), Some(6), "classic types by name");
        assert_eq!(id("patchy_mist"), None);
        assert_eq!(id("snow"), None);
        // Every keyword that should be in this part of the table is found.
        for (k, name) in WEATHER_KEYWORDS {
            assert!(id(k).is_some(), "{k} ({name}) not found");
        }
    }

    #[test]
    fn labels_and_keywords_for_hashes() {
        assert_eq!(label_for_hash(0x2F55E2BE), Some("Rain"));
        assert_eq!(keyword_for_hash(0x2F55E2BE), Some("rain"));
        assert_eq!(label_for_hash(joaat_lower("am_shower_w")), Some("Showers (winter)"));
        assert_eq!(keyword_for_hash(joaat_lower("am_shower_w")), None);
        assert_eq!(label_for_hash(0xA5285968), None, "#15 is unknown");
        // Every keyword points at a known type.
        for (_, name) in WEATHER_KEYWORDS {
            assert!(WEATHER_TYPES.iter().any(|(n, _)| n == name), "{name}");
        }
    }
}
