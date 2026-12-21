//! Device configuration and parser types.
//!
//! Each device is described by a `DeviceConfig` that maps feature names
//! to function block addresses and declares which features are available.

use crate::protocol::encode_mode_name;

/// A function block address: (fblock_id, function_id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Addr(pub u8, pub u8);

/// Device identification.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: &'static str,
    pub codename: &'static str,
    pub platform: &'static str,
}

/// Preset audio mode.
#[derive(Debug, Clone)]
pub struct PresetMode {
    pub idx: u8,
    pub description: &'static str,
}

/// Parsed mode configuration.
#[derive(Debug, Clone)]
pub struct ModeConfig {
    pub mode_idx: u8,
    pub name: String,
    pub cnc_level: u8,
    pub spatial: u8,
    pub wind_block: bool,
    pub anc_toggle: bool,
    pub editable: bool,
    pub configured: bool,
    pub prompt_b1: u8,
    pub prompt_b2: u8,
}

/// Parsed EQ band.
#[derive(Debug, Clone)]
pub struct EqBand {
    pub band_id: u8,
    pub name: &'static str,
    pub current: i8,
    pub min_val: i8,
    pub max_val: i8,
}

/// Button mapping.
#[derive(Debug, Clone)]
pub struct ButtonMapping {
    pub button_id: u8,
    pub button_name: &'static str,
    pub event: u8,
    pub event_name: &'static str,
    pub action: u8,
    pub action_name: &'static str,
}

/// A component battery reading from a device with multiple cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryReading {
    pub component_id: u8,
    pub level: u8,
}

/// Aggregate and component levels parsed from one battery response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryStatus {
    pub aggregate: u8,
    pub readings: Vec<BatteryReading>,
}

/// Audio source information.
#[derive(Debug, Clone)]
pub struct AudioSource {
    pub source_type: &'static str,
    pub source_mac: Option<String>,
}

/// Full device status snapshot.
#[derive(Debug, Clone)]
pub struct DeviceStatus {
    pub battery: u8,
    pub battery_readings: Vec<BatteryReading>,
    pub mode: String,
    pub mode_idx: u8,
    pub cnc_level: u8,
    pub cnc_max: u8,
    pub eq: Vec<EqBand>,
    pub name: String,
    pub firmware: String,
    pub sidetone: String,
    pub multipoint: bool,
    pub auto_pause: bool,
    pub prompts_enabled: bool,
    pub prompts_language: String,
}

/// Feature addresses for a device. None means the device doesn't support it.
#[derive(Debug, Clone)]
pub struct DeviceConfig {
    pub info: DeviceInfo,
    /// RFCOMM channel for BMAP (2 for newer devices, 8 for QC35).
    pub rfcomm_channel: u8,
    /// Init packet required before device responds (Some((fblock, func)) for QC35).
    pub init_packet: Option<Addr>,
    /// SETGET [9.2] NotificationByFblock payload sent on connect. The NC 700
    /// applies SETGET writes but only answers them once notifications are on.
    pub notifications: Option<&'static [u8]>,
    /// `status` shows only settings the device has (NC 700), instead of "off" for the rest.
    pub status_supported_only: bool,
    /// New names must pass the Bose app's check (NC 700); see `check_bose_music_name`.
    pub bose_music_names: bool,
    pub battery: Option<Addr>,
    /// Component IDs and display labels for multi-cell battery responses.
    pub battery_components: &'static [(u8, &'static str)],
    /// Component ID used for the generic aggregate battery value.
    pub battery_aggregate_id: Option<u8>,
    /// Component IDs whose lowest level stands in for a missing aggregate.
    pub battery_aggregate_sources: &'static [u8],
    pub firmware: Option<Addr>,
    pub product_name: Option<Addr>,
    pub voice_prompts: Option<Addr>,
    pub cnc: Option<Addr>,
    pub eq: Option<Addr>,
    pub buttons: Option<Addr>,
    pub multipoint: Option<Addr>,
    pub sidetone: Option<Addr>,
    pub auto_pause: Option<Addr>,
    pub auto_answer: Option<Addr>,
    /// CNC presets the button cycles through: [selected, step, step, step] (NC 700 [1.15]).
    pub cnc_presets: Option<Addr>,
    /// Remember the last CNC level, bool (NC 700 [1.14]).
    pub cnc_persist: Option<Addr>,
    /// ANR mode address (QC35: off/high/wind/low at [1.6]).
    pub anr: Option<Addr>,
    pub pairing: Option<Addr>,
    pub routing: Option<Addr>,
    pub source: Option<Addr>,
    pub power: Option<Addr>,
    pub get_all_modes: Option<Addr>,
    pub current_mode: Option<Addr>,
    pub mode_config: Option<Addr>,
    pub favorites: Option<Addr>,
    /// AudioModesSettingsConfig [31.10] — direct CNC/spatial/wind/ANC control.
    pub audio_settings: Option<Addr>,
    pub preset_modes: &'static [(&'static str, PresetMode)],
    pub editable_slots: &'static [u8],
    /// Device-specific ModeConfig STATUS parser. None if device has no mode config.
    pub parse_mode_config: Option<fn(&[u8]) -> Option<ModeConfig>>,
    /// Device-specific ModeConfig SETGET builder.
    pub build_mode_config: Option<fn(u8, &str, u8, u8, bool, bool, u8, u8) -> Vec<u8>>,
    /// Whether the ModeConfig or audio settings layout exposes an ANC toggle bit.
    pub supports_anc_toggle: bool,
    /// CNC is written with SETGET [1.5] payload [level, 1] (QC Earbuds);
    /// AudioSettings [31.10] and ModeConfig [31.6] writes are unavailable.
    pub cnc_direct_setget: bool,
    /// ANC on/off is bit 0 of CNC [1.5]'s flags byte: [steps, step, flags] (NC 700).
    pub anc_in_cnc: bool,
    /// Addresses the device can read but bosectl refuses to write, because
    /// no write to them has been checked on the hardware.
    pub read_only: &'static [Addr],
}

// ── Shared Parsers ──────────────────────────────────────────────────────────

pub fn parse_battery(payload: &[u8]) -> Option<u8> {
    payload.first().copied()
}

/// Parse four-byte component battery records from [2.2].
pub fn parse_battery_readings(payload: &[u8]) -> Result<Vec<BatteryReading>, String> {
    if payload.len() % 4 != 0 {
        return Err("Malformed battery response".into());
    }
    let mut readings = Vec::new();
    let mut seen_components = Vec::new();
    for record in payload.chunks_exact(4) {
        let component_id = record[3];
        if seen_components.contains(&component_id) {
            return Err(format!("Duplicate battery component {}", component_id));
        }
        seen_components.push(component_id);
        if record[0] <= 100 {
            readings.push(BatteryReading {
                component_id,
                level: record[0],
            });
        }
    }
    Ok(readings)
}

pub fn parse_firmware(payload: &[u8]) -> String {
    String::from_utf8_lossy(payload).into_owned()
}

pub fn parse_product_name(payload: &[u8]) -> String {
    if payload.len() > 1 {
        String::from_utf8_lossy(&payload[1..]).into_owned()
    } else {
        String::new()
    }
}

pub fn parse_cnc(payload: &[u8]) -> (u8, u8) {
    if payload.len() >= 3 {
        (payload[1], payload[0].saturating_sub(1))
    } else {
        (0, 10)
    }
}

pub fn parse_eq(payload: &[u8]) -> Vec<EqBand> {
    let names: &[&str] = &["Bass", "Mid", "Treble"];
    let mut bands = Vec::new();
    let mut i = 0;
    while i + 3 < payload.len() {
        let min_val = payload[i] as i8;
        let max_val = payload[i + 1] as i8;
        let current = payload[i + 2] as i8;
        let band_id = payload[i + 3];
        bands.push(EqBand {
            band_id,
            name: names.get(band_id as usize).copied().unwrap_or("Unknown"),
            current,
            min_val,
            max_val,
        });
        i += 4;
    }
    bands
}

/// Multipoint GET [1.10]: whether multipoint is on (bit 0).
///
/// The byte holds three flags, as the Bose app reads them: bit 0 (0x01) on,
/// bit 1 (0x02) supported, bit 2 (0x04) can be turned off. The Bose app
/// shows its multipoint switch only when bit 2 is set. See NOTES.md.
pub fn parse_multipoint(payload: &[u8]) -> bool {
    payload.first().map_or(false, |b| b & 0x01 != 0)
}

pub fn parse_bool(payload: &[u8]) -> bool {
    payload.first().map_or(false, |b| *b != 0)
}

pub fn parse_sidetone(payload: &[u8]) -> &'static str {
    if payload.len() >= 2 {
        match payload[1] {
            0 => "off",
            1 => "high",
            2 => "medium",
            3 => "low",
            _ => "unknown",
        }
    } else {
        "off"
    }
}

pub fn parse_voice_prompts(payload: &[u8]) -> (bool, &'static str) {
    if let Some(&b) = payload.first() {
        let enabled = (b >> 5) & 1 != 0;
        let lang = b & 0x1F;
        let lang_name = match lang {
            0 => "UK English",
            1 => "US English",
            2 => "French",
            3 => "Italian",
            4 => "German",
            5 => "EU Spanish",
            6 => "MX Spanish",
            7 => "BR Portuguese",
            8 => "Mandarin",
            9 => "Korean",
            10 => "Russian",
            11 => "Polish",
            12 => "Hebrew",
            13 => "Turkish",
            14 => "Dutch",
            15 => "Japanese",
            16 => "Cantonese",
            17 => "Arabic",
            18 => "Swedish",
            19 => "Danish",
            20 => "Norwegian",
            21 => "Finnish",
            22 => "Hindi",
            _ => "Unknown",
        };
        (enabled, lang_name)
    } else {
        (false, "Unknown")
    }
}

pub fn parse_anr(payload: &[u8]) -> &'static str {
    match payload.first() {
        Some(0) => "off",
        Some(1) => "high",
        Some(2) => "wind",
        Some(3) => "low",
        _ => "unknown",
    }
}

pub fn parse_buttons(payload: &[u8]) -> Option<ButtonMapping> {
    if payload.len() < 3 {
        return None;
    }
    let bid = payload[0];
    let evt = payload[1];
    let action = payload[2];

    let button_name = match bid {
        0 => "DistalCnc",
        2 => "Vpa",
        3 => "RightShortcut",
        4 => "LeftShortcut",
        16 => "Action",
        128 => "Shortcut",
        _ => "Unknown",
    };

    let event_name = match evt {
        3 => "short_press",
        4 => "single_press",
        5 => "press_and_hold",
        6 => "double_press",
        8 => "triple_press",
        9 => "long_press",
        10 => "very_long_press",
        _ => "unknown",
    };

    let action_name = match action {
        0 => "NotConfigured",
        1 => "VPA",
        2 => "ANC",
        3 => "BatteryLevel",
        4 => "PlayPause",
        5 => "IncreaseCNC",
        6 => "DecreaseCNC",
        7 => "ToggleWakeWord",
        8 => "SwitchDevice",
        9 => "ConversationMode",
        10 => "TrackForward",
        11 => "TrackBack",
        12 => "FetchNotifications",
        13 => "WindMode",
        14 => "Disabled",
        15 => "ClientInteraction",
        16 => "SpotifyGo",
        17 => "ModesCarousel",
        19 => "SpatialAudioMode",
        20 => "LineInSwitch",
        21 => "Linking",
        _ => "Unknown",
    };

    Some(ButtonMapping {
        button_id: bid,
        button_name,
        event: evt,
        event_name,
        action,
        action_name,
    })
}

/// Resolve a button name to its ID.
pub fn button_id_from_name(name: &str) -> Option<u8> {
    match name.to_ascii_lowercase().as_str() {
        "distalcnc" => Some(0),
        "vpa" => Some(2),
        "rightshortcut" => Some(3),
        "leftshortcut" => Some(4),
        "action" => Some(16),
        "shortcut" => Some(128),
        _ => None,
    }
}

/// Resolve an event name to its ID.
pub fn event_id_from_name(name: &str) -> Option<u8> {
    match name.to_ascii_lowercase().as_str() {
        "rising_edge" => Some(1),
        "falling_edge" => Some(2),
        "short_press" => Some(3),
        "single_press" => Some(4),
        "press_and_hold" => Some(5),
        "double_press" => Some(6),
        "double_press_hold" => Some(7),
        "triple_press" => Some(8),
        "long_press" => Some(9),
        "very_long_press" => Some(10),
        _ => None,
    }
}

/// Resolve an action name to its ID.
pub fn action_id_from_name(name: &str) -> Option<u8> {
    match name.to_ascii_lowercase().as_str() {
        "notconfigured" => Some(0),
        "vpa" => Some(1),
        "anc" => Some(2),
        "batterylevel" => Some(3),
        "playpause" => Some(4),
        "increasecnc" => Some(5),
        "decreasecnc" => Some(6),
        "togglewakeword" => Some(7),
        "switchdevice" => Some(8),
        "conversationmode" => Some(9),
        "trackforward" => Some(10),
        "trackback" => Some(11),
        "fetchnotifications" => Some(12),
        "windmode" => Some(13),
        "disabled" => Some(14),
        "clientinteraction" => Some(15),
        "spotifygo" => Some(16),
        "modescarousel" => Some(17),
        "spatialaudiomode" => Some(19),
        "lineinswitch" => Some(20),
        "linking" => Some(21),
        _ => None,
    }
}

/// Parse AudioManagement SOURCE GET [5.1] response.
pub fn parse_source(payload: &[u8]) -> AudioSource {
    if payload.len() < 3 {
        return AudioSource { source_type: "none", source_mac: None };
    }
    let (source_type, mac) = match payload[2] {
        0 => ("none", None),
        1 => {
            let mac = if payload.len() >= 9 {
                Some(format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
                    payload[3], payload[4], payload[5], payload[6], payload[7], payload[8]))
            } else {
                None
            };
            ("bluetooth", mac)
        }
        2 => ("auxiliary", None),
        _ => ("unknown", None),
    };
    AudioSource { source_type, source_mac: mac }
}

/// Build DeviceManagement ROUTING START [4.12] payload.
/// flags=0x82 (bit7=UP, bit1=device slot), followed by 6-byte MAC.
pub fn build_routing(mac_str: &str) -> Result<Vec<u8>, String> {
    let parts: Vec<&str> = mac_str.split(':').collect();
    if parts.len() != 6 {
        return Err("MAC must be XX:XX:XX:XX:XX:XX".into());
    }
    let mut payload = vec![0x82u8];
    for part in parts {
        payload.push(u8::from_str_radix(part, 16).map_err(|_| "Invalid MAC byte")?);
    }
    Ok(payload)
}

/// Build a button remap SETGET payload: [buttonId, eventType, actionMode].
pub fn build_buttons(button_id: u8, event: u8, action: u8) -> Vec<u8> {
    vec![button_id, event, action]
}

/// Parse a 48-byte ModeConfig STATUS response (QC Ultra 2 / newer firmware).
///
/// STATUS offsets: CNC=42, spatial=44, wind=46, anc=47. Byte 45 mirrors
/// the editable flag; the firmware inserts it when expanding the 40-byte
/// SETGET layout into the 48-byte STATUS reply.
/// This function is passed as `parse_mode_config` in the QC Ultra 2 config.
pub fn parse_mode_config_qc_ultra2(payload: &[u8]) -> Option<ModeConfig> {
    if payload.len() < 6 {
        return None;
    }

    let mode_idx = payload[0];
    let prompt_b1 = payload[1];
    let prompt_b2 = payload[2];

    if payload.len() >= 48 {
        let editable = payload[3] != 0;
        let configured = payload[4] != 0;
        let name_bytes = &payload[6..38];
        let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(32);
        let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();

        Some(ModeConfig {
            mode_idx,
            name,
            cnc_level: payload[42],
            spatial: payload[44],
            wind_block: payload[46] != 0,
            anc_toggle: payload[47] != 0,
            editable,
            configured,
            prompt_b1,
            prompt_b2,
        })
    } else if payload.len() >= 40 {
        // SETGET echo format
        let name_bytes = &payload[3..35];
        let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(32);
        let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();

        Some(ModeConfig {
            mode_idx,
            name,
            cnc_level: payload[35],
            spatial: payload[37],
            wind_block: payload[38] != 0,
            anc_toggle: payload[39] != 0,
            editable: true,
            configured: true,
            prompt_b1,
            prompt_b2,
        })
    } else {
        None
    }
}

/// Parse a 47-byte ModeConfig STATUS response (QuietComfort Headphones/prince).
///
/// STATUS offsets: CNC=42, spatial=44, wind=46. No anc_toggle byte.
/// SETGET echo format is 39 bytes: CNC=35, spatial=37, wind=38.
pub fn parse_mode_config_prince(payload: &[u8]) -> Option<ModeConfig> {
    if payload.len() < 6 {
        return None;
    }

    let mode_idx = payload[0];
    let prompt_b1 = payload[1];
    let prompt_b2 = payload[2];

    if payload.len() >= 47 {
        let editable = payload[3] != 0;
        let configured = payload[4] != 0;
        let name_bytes = &payload[6..38];
        let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(32);
        let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();

        Some(ModeConfig {
            mode_idx,
            name,
            cnc_level: payload[42],
            spatial: payload[44],
            wind_block: payload[46] != 0,
            anc_toggle: false,
            editable,
            configured,
            prompt_b1,
            prompt_b2,
        })
    } else if payload.len() >= 39 {
        let name_bytes = &payload[3..35];
        let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(32);
        let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();

        Some(ModeConfig {
            mode_idx,
            name,
            cnc_level: payload[35],
            spatial: payload[37],
            wind_block: payload[38] != 0,
            anc_toggle: false,
            editable: true,
            configured: true,
            prompt_b1,
            prompt_b2,
        })
    } else {
        None
    }
}

/// Parse a 44-byte ModeConfig STATUS response (QuietComfort Earbuds/lando).
///
/// Name at [6..38]; the 6-byte tail is not understood and SETGET on this
/// firmware fails with a Length error, so only identity and flags are read.
pub fn parse_mode_config_44(payload: &[u8]) -> Option<ModeConfig> {
    if payload.len() < 6 {
        return None;
    }
    let mode_idx = payload[0];
    let prompt_b1 = payload[1];
    let prompt_b2 = payload[2];
    let (editable, configured, name_bytes) = if payload.len() >= 44 {
        (payload[3] != 0, payload[4] != 0, &payload[6..38])
    } else {
        (false, false, &payload[6..])
    };
    let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
    let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();
    Some(ModeConfig {
        mode_idx,
        name,
        cnc_level: 0,
        spatial: 0,
        wind_block: false,
        anc_toggle: false,
        editable,
        configured,
        prompt_b1,
        prompt_b2,
    })
}

/// Build a 40-byte ModeConfig SETGET payload.
pub fn build_mode_config_40(
    mode_idx: u8, name: &str, cnc_level: u8, spatial: u8,
    wind_block: bool, anc_toggle: bool, prompt_b1: u8, prompt_b2: u8,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(40);
    payload.push(mode_idx);
    payload.push(prompt_b1);
    payload.push(prompt_b2);
    payload.extend_from_slice(&encode_mode_name(name));
    payload.push(cnc_level);
    payload.push(0); // auto_cnc
    payload.push(spatial);
    payload.push(if wind_block { 1 } else { 0 });
    payload.push(if anc_toggle { 1 } else { 0 });
    payload
}

/// Build a 39-byte ModeConfig SETGET payload (QuietComfort Headphones/prince).
pub fn build_mode_config_39(
    mode_idx: u8, name: &str, cnc_level: u8, spatial: u8,
    wind_block: bool, _anc_toggle: bool, prompt_b1: u8, prompt_b2: u8,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(39);
    payload.push(mode_idx);
    payload.push(prompt_b1);
    payload.push(prompt_b2);
    payload.extend_from_slice(&encode_mode_name(name));
    payload.push(cnc_level);
    payload.push(0); // auto_cnc
    payload.push(spatial);
    payload.push(if wind_block { 1 } else { 0 });
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(text: &str) -> Vec<u8> {
        let text = text.trim();
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn test_parse_battery() {
        assert_eq!(parse_battery(&[0x50, 0xff, 0xff, 0x00]), Some(0x50));
        assert_eq!(parse_battery(&[]), None);
    }

    #[test]
    fn test_parse_battery_readings() {
        let payload = decode_hex(include_str!(
            "../../fixtures/packets/qc-ultra2-earbuds/battery-status.hex"
        ));
        assert_eq!(
            parse_battery_readings(&payload).unwrap(),
            vec![
                BatteryReading {
                    component_id: 1,
                    level: 60
                },
                BatteryReading {
                    component_id: 2,
                    level: 60
                },
                BatteryReading {
                    component_id: 4,
                    level: 60
                },
                BatteryReading {
                    component_id: 3,
                    level: 80
                },
            ]
        );
        assert_eq!(
            parse_battery_readings(&[
                0x50,0xff,0xff,0x03, 0x46,0xff,0xff,0x04,
                0x32,0xff,0xff,0x09, 0x3c,0xff,0xff,0x01,
                0x3c,0xff,0xff,0x02,
            ])
            .unwrap()
            .iter()
            .map(|reading| reading.component_id)
            .collect::<Vec<_>>(),
            vec![3, 4, 9, 1, 2],
        );
        assert_eq!(
            parse_battery_readings(&[0x50, 0xff]),
            Err("Malformed battery response".to_string()),
        );
        assert_eq!(
            parse_battery_readings(&[
                0x3c, 0xff, 0xff, 0x01, 0x50, 0xff, 0xff, 0x01,
            ]),
            Err("Duplicate battery component 1".to_string()),
        );
    }

    #[test]
    fn test_parse_firmware() {
        let payload = b"8.2.20+g34cf029";
        assert_eq!(parse_firmware(payload), "8.2.20+g34cf029");
    }

    #[test]
    fn test_parse_product_name() {
        let payload = b"\x00Fargo";
        assert_eq!(parse_product_name(payload), "Fargo");
    }

    #[test]
    fn test_parse_cnc() {
        assert_eq!(parse_cnc(&[0x0b, 0x07, 0x03]), (7, 10));
    }

    #[test]
    fn test_parse_eq() {
        let payload = vec![0xf6, 0x0a, 0x03, 0x00, 0xf6, 0x0a, 0xfe, 0x01, 0xf6, 0x0a, 0xfa, 0x02];
        let bands = parse_eq(&payload);
        assert_eq!(bands.len(), 3);
        assert_eq!(bands[0].name, "Bass");
        assert_eq!(bands[0].current, 3);
        assert_eq!(bands[1].current, -2);
        assert_eq!(bands[2].current, -6);
    }

    #[test]
    fn test_parse_multipoint() {
        assert!(parse_multipoint(&[0x07]));
        assert!(parse_multipoint(&[0x01]));
        assert!(!parse_multipoint(&[0x06]));
        // The 700: supported and on, but it can't be turned off.
        assert!(parse_multipoint(&[0x03]));
        assert!(!parse_multipoint(&[]));
    }

    #[test]
    fn test_parse_buttons() {
        let payload = vec![0x80, 0x09, 0x0e, 0x00, 0x09, 0x40, 0x02];
        let btn = parse_buttons(&payload).unwrap();
        assert_eq!(btn.button_name, "Shortcut");
        assert_eq!(btn.event_name, "long_press");
        assert_eq!(btn.action_name, "Disabled");
    }

    #[test]
    fn test_parse_buttons_qc35_action() {
        let payload = vec![0x10, 0x04, 0x01, 0x07];
        let btn = parse_buttons(&payload).unwrap();
        assert_eq!(btn.button_name, "Action");
        assert_eq!(btn.event_name, "single_press");
        assert_eq!(btn.action_name, "VPA");
    }

    #[test]
    fn test_build_buttons() {
        assert_eq!(build_buttons(0x10, 0x04, 0x02), vec![0x10, 0x04, 0x02]);
    }

    #[test]
    fn test_button_name_resolution() {
        assert_eq!(button_id_from_name("Action"), Some(16));
        assert_eq!(button_id_from_name("Shortcut"), Some(128));
        assert_eq!(button_id_from_name("nope"), None);
        assert_eq!(event_id_from_name("single_press"), Some(4));
        assert_eq!(action_id_from_name("ANC"), Some(2));
        assert_eq!(action_id_from_name("VPA"), Some(1));
        assert_eq!(action_id_from_name("Disabled"), Some(14));
    }

    #[test]
    fn test_build_buttons_roundtrip() {
        let payload = build_buttons(0x10, 0x04, 0x02);
        let btn = parse_buttons(&payload).unwrap();
        assert_eq!(btn.button_name, "Action");
        assert_eq!(btn.event_name, "single_press");
        assert_eq!(btn.action_name, "ANC");
    }

    #[test]
    fn test_build_mode_config() {
        let payload = build_mode_config_40(5, "Custom", 7, 2, true, true, 0, 0);
        assert_eq!(payload.len(), 40);
        assert_eq!(payload[0], 5);
        assert_eq!(payload[35], 7);  // cnc
        assert_eq!(payload[37], 2);  // spatial
        assert_eq!(payload[38], 1);  // wind_block
        assert_eq!(payload[39], 1);  // anc_toggle
    }

    #[test]
    fn test_build_mode_config_39() {
        let payload = build_mode_config_39(3, "Music", 5, 0, true, false, 0, 12);
        assert_eq!(payload.len(), 39);
        assert_eq!(payload[0], 3);
        assert_eq!(payload[1], 0);
        assert_eq!(payload[2], 12);
        assert_eq!(&payload[3..8], b"Music");
        assert_eq!(payload[35], 5);
        assert_eq!(payload[38], 1);
    }

    #[test]
    fn test_parse_mode_config_prince_capture() {
        let payload = vec![
            0x03,0x00,0x0c,0x01,0x01,0x00,0x4d,0x75,0x73,0x69,0x63,0x00,0x00,0x00,0x00,0x00,
            0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
            0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x09,0x05,0x00,0x00,0x00,0x00,
        ];
        let mc = parse_mode_config_prince(&payload).unwrap();
        assert_eq!(mc.mode_idx, 3);
        assert_eq!(mc.prompt_b2, 12);
        assert_eq!(mc.name, "Music");
        assert_eq!(mc.cnc_level, 5);
        assert!(!mc.wind_block);
        assert!(!mc.anc_toggle);
    }

    /// Empty custom slot as the QC Ultra 2 reports it (firmware 8.2.20):
    /// byte 45 is 1 on every editable slot, wind block lives at byte 46.
    fn qc_ultra2_status_48(wind: u8, byte45: u8) -> Vec<u8> {
        let mut p = vec![0u8; 48];
        p[0] = 4;
        p[3] = 1;
        p[6..10].copy_from_slice(b"None");
        p[41] = 0x1d;
        p[45] = byte45;
        p[46] = wind;
        p
    }

    #[test]
    fn test_parse_mode_config_qc_ultra2_wind_block_offset() {
        let mc = parse_mode_config_qc_ultra2(&qc_ultra2_status_48(0, 1)).unwrap();
        assert_eq!(mc.mode_idx, 4);
        assert!(mc.editable);
        assert!(!mc.wind_block, "byte 45 must not be read as wind block");

        let mc = parse_mode_config_qc_ultra2(&qc_ultra2_status_48(1, 1)).unwrap();
        assert!(mc.wind_block);

        // Byte 45 clear and byte 46 set: only a parser reading byte 46
        // reports wind block on.
        let mc = parse_mode_config_qc_ultra2(&qc_ultra2_status_48(1, 0)).unwrap();
        assert!(mc.wind_block, "wind block must be read from byte 46");
    }
}
