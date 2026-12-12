# GTA VI weather types (Xbox Series 1.0.2.1, build 1794606036)

The game's live weather table (`g_Weather`, 168 entries). **ID** is the table index that `/weather <ID>`
and `weather_set_persist` take. **Name** is the weather type name; the table stores its lowercase
Jenkins (joaat) hash, so names match on any build even if IDs move.

Sources: the table and hashes are from the old GotTwoApples trainer's live scan
(`Larp/bin/GotTwoApples/weathers_found.txt`, 2026-12-11); names are from Kerosene 0.10.2's weather
list and the trainer's names, matched by hash (167 of 168; #15 is unknown). In-game notes from the trainer (2026-12-06) agree:
44/118/147 looked like rain + thunder (Tropical Storm) and 45/148 like a hurricane.

- **0–16** are the classic base types. `/weather` takes numbers 17–167 only, but `hail`,
  `sandstorm` and the other classic types work by name.
- **17–47** are the main weathers, the ones Kerosene's menu lists.
- **48–154** are seasonal versions (`_w` winter, `_sp` spring, `_su` summer, `_au` autumn).
- **155–167** are mission weathers.

| ID | Name | Display name | Hash |
|---:|---|---|---|
| 0 | `highpressure` | Highpressure | `0xF5A87B65` |
| 1 | `sunny` | Sunny | `0x614A1F91` |
| 2 | `misty` | Misty | `0x5974E8E5` |
| 3 | `fog` | Fog | `0xD61BDE01` |
| 4 | `clouds` | Clouds | `0x30FDAF5C` |
| 5 | `overcast` | Overcast | `0xBB898D2D` |
| 6 | `overcastdark` | Dark Overcast | `0x19D4F1D9` |
| 7 | `drizzle` | Drizzle | `0x995C7F44` |
| 8 | `rain` | Rain | `0x54A69840` |
| 9 | `thunder` | Thunder | `0xB677829F` |
| 10 | `thunderstorm` | Thunderstorm | `0x7C1C4A13` |
| 11 | `hurricane` | Hurricane | `0x320D0951` |
| 12 | `shower` | Shower | `0xE72679D5` |
| 13 | `hail` | Hail | `0x75A9E268` |
| 14 | `sandstorm` | Sandstorm | `0xB17F6111` |
| 15 | *unknown* | | `0xA5285968` |
| 16 | `am_overcast_light` | Light Overcast | `0xCD489A71` |
| 17 | `am_highpressure` | High Pressure | `0x631A746F` |
| 18 | `am_highpressure_cool` | High Pressure, Cool | `0x6014DE95` |
| 19 | `am_clear` | Clear | `0xCF3A0F21` |
| 20 | `am_clear_cool` | Clear, Cool | `0x8063D721` |
| 21 | `am_sunny` | Sunny | `0x57F53C65` |
| 22 | `am_misty` | Misty | `0x600EB461` |
| 23 | `am_patchymist` | Patchy Mist | `0x9B48E592` |
| 24 | `am_fog` | Fog | `0x9033FF87` |
| 25 | `am_veryfoggy` | Thick Fog | `0x6563BA05` |
| 26 | `am_scattered_clouds` | Scattered Clouds | `0x4C624F34` |
| 27 | `am_clouds` | Cloudy | `0x744768B7` |
| 28 | `am_mixed` | Mixed Clouds | `0xE606165B` |
| 29 | `am_mixed_heavy` | Heavy Clouds | `0xA3B49346` |
| 30 | `am_overcast_bright` | Bright Overcast | `0xBCA2F75C` |
| 31 | `am_overcast` | Overcast | `0x5EBC0DF0` |
| 32 | `am_haze` | Haze | `0x1FE6D881` |
| 33 | `am_haze_cool` | Haze, Cool | `0x379A9462` |
| 34 | `am_veryhaze` | Heavy Haze | `0x5299CDA2` |
| 35 | `am_heavyrain` | Heavy Rain | `0xC989B7CA` |
| 36 | `am_rain` | Rain | `0x2F55E2BE` |
| 37 | `am_shower` | Showers | `0x45FE30AC` |
| 38 | `am_heavyshowera` | Heavy Showers | `0x4C70F697` |
| 39 | `am_heavyshowerb` | Heavy Showers 2 | `0x5F161BE1` |
| 40 | `am_drizzle` | Drizzle | `0x1A537E25` |
| 41 | `am_thunder` | Thunder | `0x65579A43` |
| 42 | `am_thunder_lightning` | Thunder and Lightning | `0xD3219601` |
| 43 | `am_thunder_storm` | Thunderstorm | `0xFA4D667F` |
| 44 | `am_tropical_storm` | Tropical Storm | `0x06695AA4` |
| 45 | `am_hurricane` | Hurricane | `0x03653F47` |
| 46 | `am_convection` | Storm Clouds Building | `0xF54C62EE` |
| 47 | `am_seafog` | Sea Fog | `0xAEB5CE91` |
| 48 | `am_highpressure_w` | High Pressure (winter) | `0x93874CE2` |
| 49 | `am_highpressure_cooln_w` | High Pressure, Cool Nights | `0x2ADBAD80` |
| 50 | `am_clear_w` | Clear (winter) | `0xE7392360` |
| 51 | `am_clear_cooln_w` | Clear, Cool Nights | `0x4965BB04` |
| 52 | `am_sunny_w` | Sunny (winter) | `0x065B91AE` |
| 53 | `am_mixed_w` | Mixed Clouds (winter) | `0x6C34436A` |
| 54 | `am_misty_w` | Misty (winter) | `0x839EF13C` |
| 55 | `am_patchymist_w` | Patchy Mist (winter) | `0x649B7554` |
| 56 | `am_fog_w` | Fog (winter) | `0xC8702166` |
| 57 | `am_veryfoggy_w` | Thick Fog (winter) | `0xE20F6B29` |
| 58 | `am_overcast_bright_w` | Bright Overcast (winter) | `0xFFC32DA9` |
| 59 | `am_scattered_clouds_w` | Scattered Clouds (winter) | `0x84AFB8DC` |
| 60 | `am_drizzle_w` | Drizzle (winter) | `0x42E1B4E4` |
| 61 | `am_shower_w` | Showers (winter) | `0x29FEDF36` |
| 62 | `am_convection_w` | Storm Clouds Building (winter) | `0xD8EB1714` |
| 63 | `am_seafog_w` | Sea Fog (winter) | `0x8B0F7305` |
| 64 | `am_highpressure_sp` | High Pressure (spring) | `0x4C4EFB9C` |
| 65 | `am_highpressure_cooln_sp` | High Pressure, Cool (spring) | `0x99B2C992` |
| 66 | `am_clear_sp` | Clear (spring) | `0x03B6A39B` |
| 67 | `am_sunny_sp` | Sunny (spring) | `0x5C46EF51` |
| 68 | `am_scattered_clouds_sp` | Scattered Clouds (spring) | `0xA710CC6B` |
| 69 | `am_mixed_sp` | Mixed Clouds (spring) | `0xD544E88C` |
| 70 | `am_overcast_bright_sp` | Bright Overcast (spring) | `0x338D5A98` |
| 71 | `am_clouds_sp` | Cloudy (spring) | `0xA12D089E` |
| 72 | `am_drizzle_sp` | Drizzle (spring) | `0x7FD1ED76` |
| 73 | `am_rain_sp` | Rain (spring) | `0x53C9E2F1` |
| 74 | `am_heavyrain_sp` | Heavy Rain (spring) | `0x2CEDDAA8` |
| 75 | `am_shower_sp` | Showers (spring) | `0xFB24BC2D` |
| 76 | `am_shower_clear_sp` | Showers, Clearing | `0x8A190DDB` |
| 77 | `am_shower_mixed_sp` | Showers, Mixed Clouds | `0x36B0AE4D` |
| 78 | `am_shower_mixedh_sp` | Showers, Heavy Clouds | `0xFFD5D8B7` |
| 79 | `am_shower_thin_sp` | Showers, Thin Clouds | `0x15E652CD` |
| 80 | `am_shower_thick_sp` | Showers, Thick Clouds | `0x33001E02` |
| 81 | `am_convection_sp` | Storm Clouds Building (spring) | `0xC1806B5A` |
| 82 | `am_misty_sp` | Misty (spring) | `0xA8ABA221` |
| 83 | `am_patchymist_sp` | Patchy Mist (spring) | `0x536616C0` |
| 84 | `am_fog_sp` | Fog (spring) | `0x03F7CF58` |
| 85 | `am_veryfoggy_sp` | Thick Fog (spring) | `0x675355EA` |
| 86 | `am_seafog_sp` | Sea Fog (spring) | `0x5F2A5843` |
| 87 | `am_highpressure_su` | High Pressure (summer) | `0xF1444588` |
| 88 | `am_clear_su` | Clear (summer) | `0xB6D609DB` |
| 89 | `am_sunny_su` | Sunny (summer) | `0x939FDE02` |
| 90 | `am_clear_cool_su` | Clear, Cool (summer) | `0x194E77F6` |
| 91 | `am_scattered_clouds_su` | Scattered Clouds (summer) | `0xF0D2DFEE` |
| 92 | `am_scattered_cool_clouds_su` | Scattered Clouds, Cool | `0xA16949BE` |
| 93 | `am_clouds_su` | Cloudy (summer) | `0x8C065E51` |
| 94 | `am_haze_su` | Haze (summer) | `0xF9355365` |
| 95 | `am_haze_cool_su` | Haze, Cool (summer) | `0x825BB78A` |
| 96 | `am_veryhaze_su` | Heavy Haze (summer) | `0xCFC8C858` |
| 97 | `am_mixed_su` | Mixed Clouds (summer) | `0x3A56B2B2` |
| 98 | `am_mixed_cool_su` | Mixed Clouds, Cool | `0xEB29AE48` |
| 99 | `am_mixed_heavy_su` | Heavy Clouds (summer) | `0x7CA23E01` |
| 100 | `am_overcast_bright_su` | Bright Overcast (summer) | `0xCC230BC1` |
| 101 | `am_overcast_bright_cool_su` | Bright Overcast, Cool | `0x1A562D08` |
| 102 | `am_overcast_su` | Overcast (summer) | `0x0F245231` |
| 103 | `am_rain_su` | Rain (summer) | `0xB277204A` |
| 104 | `am_heavyrain_su` | Heavy Rain (summer) | `0xF5D36C70` |
| 105 | `am_shower_su` | Showers (summer) | `0x28591695` |
| 106 | `am_shower_clear_su` | Shower Clear (summer) | `0x4049FA3A` |
| 107 | `am_shower_mixed_su` | Shower Mixed (summer) | `0xABF218CE` |
| 108 | `am_shower_mixedh_su` | Shower Mixedh (summer) | `0xC804E97E` |
| 109 | `am_shower_thin_su` | Shower Thin (summer) | `0x414EA9A1` |
| 110 | `am_shower_thick_su` | Shower Thick (summer) | `0xC9FDCC1F` |
| 111 | `am_heavyshowera_su` | Heavy Showers (summer) | `0x69826357` |
| 112 | `am_heavyshowerb_su` | Heavy Showers 2 (summer) | `0x638B5A04` |
| 113 | `am_drizzle_su` | Drizzle (summer) | `0x67523C6F` |
| 114 | `am_thunder_su` | Thunder (summer) | `0xCF40F840` |
| 115 | `am_thunder_thick_su` | Thunder, Thick Clouds | `0x84FD42DC` |
| 116 | `am_thunder_lightning_su` | Thunder and Lightning (summer) | `0x5B0FC684` |
| 117 | `am_thunder_storm_su` | Thunderstorm (summer) | `0x770D508E` |
| 118 | `am_tropical_storm_su` | Tropical Storm (summer) | `0x48277893` |
| 119 | `am_convection_su` | Storm Clouds Building (summer) | `0x1CC021E0` |
| 120 | `am_highpressure_au` | High Pressure (autumn) | `0x66A5C215` |
| 121 | `am_clear_au` | Clear (autumn) | `0xA0730CC0` |
| 122 | `am_clear_cool_au` | Clear, Cool (autumn) | `0x1FEF95B5` |
| 123 | `am_sunny_au` | Sunny (autumn) | `0x73E28C8A` |
| 124 | `am_scattered_clouds_au` | Scattered Clouds (autumn) | `0x43F7D610` |
| 125 | `am_scattered_clouds_cool_au` | Scattered Clouds Cool (autumn) | `0x5F207315` |
| 126 | `am_clouds_au` | Cloudy (autumn) | `0xA981634B` |
| 127 | `am_mixed_au` | Mixed Clouds (autumn) | `0x5D5771EB` |
| 128 | `am_mixed_heavy_au` | Heavy Clouds (autumn) | `0xB6FBE7B4` |
| 129 | `am_haze_au` | Haze (autumn) | `0x39B6473A` |
| 130 | `am_overcast_bright_au` | Bright Overcast (autumn) | `0xEB89E1AB` |
| 131 | `am_overcast_au` | Overcast (autumn) | `0x4329EF95` |
| 132 | `am_rain_au` | Rain (autumn) | `0x2FA24E77` |
| 133 | `am_heavyrain_au` | Heavy Rain (autumn) | `0x504870D9` |
| 134 | `am_shower_au` | Showers (autumn) | `0x09A18F8E` |
| 135 | `am_shower_clear_au` | Shower Clear (autumn) | `0x8A3BC54C` |
| 136 | `am_shower_mixed_au` | Shower Mixed (autumn) | `0xD7247F6A` |
| 137 | `am_shower_mixedh_au` | Shower Mixedh (autumn) | `0x01596B6E` |
| 138 | `am_shower_thin_au` | Shower Thin (autumn) | `0x4686F736` |
| 139 | `am_shower_thick_au` | Shower Thick (autumn) | `0x92B2C984` |
| 140 | `am_heavyshowera_au` | Heavy Showers (autumn) | `0x58882776` |
| 141 | `am_heavyshowerb_au` | Heavy Showers 2 (autumn) | `0x3FD1FE72` |
| 142 | `am_drizzle_au` | Drizzle (autumn) | `0x748A55E2` |
| 143 | `am_thunder_au` | Thunder (autumn) | `0xCE56F454` |
| 144 | `am_thunder_thick_au` | Thunder Thick (autumn) | `0x12704DF4` |
| 145 | `am_thunder_lightning_au` | Thunder and Lightning (autumn) | `0x437DDD7D` |
| 146 | `am_thunder_storm_au` | Thunderstorm (autumn) | `0xCAE7FD46` |
| 147 | `am_tropical_storm_au` | Tropical Storm (autumn) | `0x0B40AF36` |
| 148 | `am_hurricane_au` | Hurricane (autumn) | `0x2392C7AC` |
| 149 | `am_misty_au` | Misty (autumn) | `0x75565573` |
| 150 | `am_patchymist_au` | Patchy Mist (autumn) | `0x098EF45B` |
| 151 | `am_fog_au` | Fog (autumn) | `0xE6BD6234` |
| 152 | `am_veryfoggy_au` | Thick Fog (autumn) | `0xB2AF5041` |
| 153 | `am_convection_au` | Storm Clouds Building (autumn) | `0xAAF11679` |
| 154 | `am_seafog_au` | Sea Fog (autumn) | `0x9837EAC2` |
| 155 | `am_mission_stealsafe` | Steal the Safe | `0x628E100A` |
| 156 | `am_mission_confront` | Confrontation | `0x510B3E60` |
| 157 | `am_mission_escort` | Escort | `0x666C0C6D` |
| 158 | `am_mission_escortmb` | Escort (Miami Beach) | `0x8547D6E5` |
| 159 | `am_mission_wheelchair` | Wheelchair | `0x8F5BD925` |
| 160 | `am_mission_launchparty` | Launch Party | `0xC08AA363` |
| 161 | `am_mission_penthouse` | Penthouse | `0x5FC97822` |
| 162 | `am_mission_confront02` | Confrontation 2 | `0x8AE060C5` |
| 163 | `am_mission_confront03` | Confrontation 3 | `0x7CB2C46A` |
| 164 | `am_mission_kidnap` | Kidnap | `0x552C0D4B` |
| 165 | `am_mission_keyscookout` | Keys Cookout | `0xBDE8630A` |
| 166 | `am_mission_airportfinale` | Airport Finale | `0xB5DE659A` |
| 167 | `am_mission_takendeal` | Taken Deal | `0x3A274B89` |
