// Device configuration and parser types.
#pragma once

#include <algorithm>
#include <array>
#include <cstdint>
#include <functional>
#include <optional>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

#include "protocol.h"

namespace bmap {

struct Addr {
    uint8_t fblock;
    uint8_t func;
    bool operator==(const Addr& o) const { return fblock == o.fblock && func == o.func; }
};

struct DeviceInfo {
    std::string name;
    std::string codename;
    std::string platform;
};

struct PresetMode {
    uint8_t idx;
    std::string description;
};

struct ModeConfig {
    uint8_t mode_idx;
    std::string name;
    uint8_t cnc_level;
    uint8_t spatial;
    bool wind_block;
    bool anc_toggle;
    bool editable;
    bool configured;
    uint8_t prompt_b1;
    uint8_t prompt_b2;
};

struct EqBand {
    uint8_t band_id;
    std::string name;
    int8_t current;
    int8_t min_val;
    int8_t max_val;
};

struct ButtonMapping {
    uint8_t button_id;
    std::string button_name;
    uint8_t event;
    std::string event_name;
    uint8_t action;
    std::string action_name;
};

struct BatteryReading {
    uint8_t component_id;
    uint8_t level;
};

struct BatteryStatus {
    uint8_t aggregate;
    std::vector<BatteryReading> readings;
};

struct AudioSource {
    std::string source_type;
    std::string source_mac; // empty if not bluetooth
};

struct DeviceStatus {
    uint8_t battery;
    std::vector<BatteryReading> battery_readings;
    std::string mode;
    uint8_t mode_idx;
    uint8_t cnc_level;
    uint8_t cnc_max;
    std::vector<EqBand> eq;
    std::string name;
    std::string firmware;
    std::string sidetone;
    bool multipoint;
    bool auto_pause;
    bool prompts_enabled;
    std::string prompts_language;
};

using ModeConfigParser = std::function<std::optional<ModeConfig>(const std::vector<uint8_t>&)>;
using ModeConfigBuilder = std::function<std::vector<uint8_t>(
    uint8_t, const std::string&, uint8_t, uint8_t, bool, bool, uint8_t, uint8_t)>;

struct DeviceConfig {
    DeviceInfo info;
    /// RFCOMM channel for BMAP (2 for newer devices, 8 for QC35).
    uint8_t rfcomm_channel = 2;
    /// Init packet required before device responds (QC35 needs GET [0.1]).
    std::optional<Addr> init_packet;
    /// SETGET [9.2] NotificationByFblock payload sent on connect (empty: none).
    /// The NC 700 applies SETGET writes but only answers them once notifications are on.
    std::vector<uint8_t> notifications;
    /// `status` shows only settings the device has (NC 700), instead of "off" or
    /// "custom(0)" for the rest.
    bool status_supported_only = false;
    /// New names must pass the Bose app's check (NC 700); see check_bose_music_name.
    bool bose_music_names = false;
    std::optional<Addr> battery;
    /// Component IDs and display labels for multi-cell battery responses.
    std::vector<std::pair<uint8_t, std::string>> battery_components;
    /// Component ID used for the generic aggregate battery value.
    std::optional<uint8_t> battery_aggregate_id;
    /// Component IDs whose lowest level stands in for a missing aggregate.
    std::vector<uint8_t> battery_aggregate_sources;
    std::optional<Addr> firmware;
    std::optional<Addr> product_name;
    std::optional<Addr> voice_prompts;
    std::optional<Addr> cnc;
    std::optional<Addr> eq;
    std::optional<Addr> buttons;
    std::optional<Addr> multipoint;
    std::optional<Addr> sidetone;
    std::optional<Addr> auto_pause;
    std::optional<Addr> auto_answer;
    /// CNC presets the button cycles through: [selected, step, step, step] (NC 700 [1.15]).
    std::optional<Addr> cnc_presets;
    /// Remember the last CNC level, bool (NC 700 [1.14]).
    std::optional<Addr> cnc_persist;
    /// ANR mode address (QC35: off/high/wind/low at [1.6]).
    std::optional<Addr> anr;
    std::optional<Addr> pairing;
    std::optional<Addr> routing;
    std::optional<Addr> source;
    std::optional<Addr> power;
    std::optional<Addr> get_all_modes;
    std::optional<Addr> current_mode;
    std::optional<Addr> mode_config;
    std::optional<Addr> favorites;
    std::optional<Addr> audio_settings;  // [31.10] direct CNC/spatial/wind/ANC
    std::vector<std::pair<std::string, PresetMode>> preset_modes;
    std::vector<uint8_t> editable_slots;
    ModeConfigParser parse_mode_config;
    ModeConfigBuilder build_mode_config;
    bool supports_anc_toggle = false;
    /// CNC is written with SETGET [1.5] payload [level, 1] (QC Earbuds);
    /// AudioSettings [31.10] and ModeConfig [31.6] writes are unavailable.
    bool cnc_direct_setget = false;
    /// ANC on/off is bit 0 of CNC [1.5]'s flags byte: [steps, step, flags] (NC 700).
    bool anc_in_cnc = false;
    /// Addresses the device can read but bosectl refuses to write, because
    /// no write to them has been checked on the hardware.
    std::vector<Addr> read_only;
};

// ── Shared Parsers ──────────────────────────────────────────────────────────

inline uint8_t parse_battery(const std::vector<uint8_t>& p) {
    return p.empty() ? 0 : p[0];
}

/// Parse four-byte component battery records from [2.2].
inline std::vector<BatteryReading> parse_battery_readings(const std::vector<uint8_t>& p) {
    if (p.size() % 4 != 0) {
        throw std::invalid_argument("Malformed battery response");
    }
    std::vector<BatteryReading> readings;
    std::vector<uint8_t> seen_components;
    for (size_t i = 0; i + 3 < p.size(); i += 4) {
        for (auto component_id : seen_components) {
            if (component_id == p[i + 3]) {
                throw std::invalid_argument(
                    "Duplicate battery component " + std::to_string(p[i + 3]));
            }
        }
        seen_components.push_back(p[i + 3]);
        if (p[i] <= 100) readings.push_back({p[i + 3], p[i]});
    }
    return readings;
}

inline std::string parse_firmware(const std::vector<uint8_t>& p) {
    return {p.begin(), p.end()};
}

inline std::string parse_product_name(const std::vector<uint8_t>& p) {
    return p.size() > 1 ? std::string(p.begin() + 1, p.end()) : "";
}

inline std::pair<uint8_t, uint8_t> parse_cnc(const std::vector<uint8_t>& p) {
    if (p.size() >= 3) return {p[1], static_cast<uint8_t>(p[0] - 1)};
    return {0, 10};
}

inline std::vector<EqBand> parse_eq(const std::vector<uint8_t>& p) {
    const char* names[] = {"Bass", "Mid", "Treble"};
    std::vector<EqBand> bands;
    for (size_t i = 0; i + 3 < p.size(); i += 4) {
        EqBand b;
        b.min_val = static_cast<int8_t>(p[i]);
        b.max_val = static_cast<int8_t>(p[i + 1]);
        b.current = static_cast<int8_t>(p[i + 2]);
        b.band_id = p[i + 3];
        b.name = (b.band_id < 3) ? names[b.band_id] : "Unknown";
        bands.push_back(std::move(b));
    }
    return bands;
}

// Multipoint GET [1.10]: whether multipoint is on (bit 0).
//
// The byte holds three flags, as the Bose app reads them: bit 0 (0x01) on,
// bit 1 (0x02) supported, bit 2 (0x04) can be turned off. The Bose app
// shows its multipoint switch only when bit 2 is set. See NOTES.md.
inline bool parse_multipoint(const std::vector<uint8_t>& p) {
    return !p.empty() && (p[0] & 0x01) != 0;
}

inline bool parse_bool(const std::vector<uint8_t>& p) {
    return !p.empty() && p[0] != 0;
}

inline std::string parse_sidetone(const std::vector<uint8_t>& p) {
    if (p.size() >= 2) {
        switch (p[1]) {
            case 0: return "off";
            case 1: return "high";
            case 2: return "medium";
            case 3: return "low";
        }
    }
    return "off";
}

inline std::pair<bool, std::string> parse_voice_prompts(const std::vector<uint8_t>& p) {
    if (p.empty()) return {false, "Unknown"};
    bool enabled = ((p[0] >> 5) & 1) != 0;
    uint8_t lang = p[0] & 0x1F;
    const char* lang_names[] = {
        "UK English", "US English", "French", "Italian", "German",
        "EU Spanish", "MX Spanish", "BR Portuguese", "Mandarin",
        "Korean", "Russian", "Polish", "Hebrew", "Turkish",
        "Dutch", "Japanese", "Cantonese", "Arabic", "Swedish",
        "Danish", "Norwegian", "Finnish", "Hindi",
    };
    std::string lang_name = (lang < 23) ? lang_names[lang] : "Unknown";
    return {enabled, lang_name};
}

inline std::string parse_anr(const std::vector<uint8_t>& p) {
    if (p.empty()) return "off";
    switch (p[0]) {
        case 0: return "off";
        case 1: return "high";
        case 2: return "wind";
        case 3: return "low";
        default: return "unknown";
    }
}

inline std::optional<ButtonMapping> parse_buttons(const std::vector<uint8_t>& p) {
    if (p.size() < 3) return std::nullopt;
    ButtonMapping btn;
    btn.button_id = p[0];
    btn.event = p[1];
    btn.action = p[2];

    auto btn_name = [](uint8_t id) -> std::string {
        switch (id) {
            case 0: return "DistalCnc"; case 2: return "Vpa";
            case 3: return "RightShortcut"; case 4: return "LeftShortcut";
            case 16: return "Action";
            case 128: return "Shortcut"; default: return "Unknown";
        }
    };
    auto evt_name = [](uint8_t e) -> std::string {
        switch (e) {
            case 3: return "short_press"; case 4: return "single_press";
            case 5: return "press_and_hold"; case 6: return "double_press";
            case 8: return "triple_press"; case 9: return "long_press";
            case 10: return "very_long_press"; default: return "unknown";
        }
    };
    auto act_name = [](uint8_t a) -> std::string {
        switch (a) {
            case 0: return "NotConfigured"; case 1: return "VPA";
            case 2: return "ANC"; case 3: return "BatteryLevel";
            case 4: return "PlayPause"; case 5: return "IncreaseCNC";
            case 6: return "DecreaseCNC"; case 7: return "ToggleWakeWord";
            case 8: return "SwitchDevice"; case 9: return "ConversationMode";
            case 10: return "TrackForward"; case 11: return "TrackBack";
            case 12: return "FetchNotifications"; case 13: return "WindMode";
            case 14: return "Disabled"; case 15: return "ClientInteraction";
            case 16: return "SpotifyGo"; case 17: return "ModesCarousel";
            case 19: return "SpatialAudioMode"; case 20: return "LineInSwitch";
            case 21: return "Linking";
            default: return "Unknown";
        }
    };

    btn.button_name = btn_name(btn.button_id);
    btn.event_name = evt_name(btn.event);
    btn.action_name = act_name(btn.action);
    return btn;
}

// ── Audio Source / Routing ──────────────────────────────────────────────────

inline AudioSource parse_source(const std::vector<uint8_t>& p) {
    AudioSource src;
    if (p.size() < 3) { src.source_type = "none"; return src; }
    switch (p[2]) {
        case 0: src.source_type = "none"; break;
        case 1: {
            src.source_type = "bluetooth";
            if (p.size() >= 9) {
                char buf[18];
                snprintf(buf, sizeof(buf), "%02X:%02X:%02X:%02X:%02X:%02X",
                         p[3], p[4], p[5], p[6], p[7], p[8]);
                src.source_mac = buf;
            }
            break;
        }
        case 2: src.source_type = "auxiliary"; break;
        default: src.source_type = "unknown"; break;
    }
    return src;
}

inline std::vector<uint8_t> build_routing(const std::string& mac_str) {
    std::vector<uint8_t> payload = {0x82};
    // Parse XX:XX:XX:XX:XX:XX
    size_t pos = 0;
    for (int i = 0; i < 6; i++) {
        payload.push_back(static_cast<uint8_t>(std::stoi(mac_str.substr(pos, 2), nullptr, 16)));
        pos += 3; // skip colon
    }
    return payload;
}

// ── Button Helpers ──────────────────────────────────────────────────────────

inline std::vector<uint8_t> build_buttons(uint8_t button_id, uint8_t event, uint8_t action) {
    return {button_id, event, action};
}

inline std::optional<uint8_t> action_id_from_name(const std::string& name) {
    if (name == "NotConfigured") return 0; if (name == "VPA") return 1;
    if (name == "ANC") return 2; if (name == "BatteryLevel") return 3;
    if (name == "PlayPause") return 4; if (name == "IncreaseCNC") return 5;
    if (name == "DecreaseCNC") return 6; if (name == "ToggleWakeWord") return 7;
    if (name == "SwitchDevice") return 8; if (name == "ConversationMode") return 9;
    if (name == "TrackForward") return 10; if (name == "TrackBack") return 11;
    if (name == "FetchNotifications") return 12; if (name == "WindMode") return 13;
    if (name == "Disabled") return 14; if (name == "ClientInteraction") return 15;
    if (name == "SpotifyGo") return 16; if (name == "ModesCarousel") return 17;
    if (name == "SpatialAudioMode") return 19; if (name == "LineInSwitch") return 20;
    if (name == "Linking") return 21;
    return std::nullopt;
}

// ── QC Ultra 2 Mode Config Parser ───────────────────────────────────────────

inline std::optional<ModeConfig> parse_mode_config_qc_ultra2(const std::vector<uint8_t>& p) {
    if (p.size() < 6) return std::nullopt;

    ModeConfig mc;
    mc.mode_idx = p[0];
    mc.prompt_b1 = p[1];
    mc.prompt_b2 = p[2];

    if (p.size() >= 48) {
        mc.editable = p[3] != 0;
        mc.configured = p[4] != 0;
        auto name_end = std::find(p.data() + 6, p.data() + 38, '\0');
        mc.name = std::string(reinterpret_cast<const char*>(p.data() + 6),
                              reinterpret_cast<const char*>(name_end));
        mc.cnc_level = p[42];
        mc.spatial = p[44];
        mc.wind_block = p[46] != 0;  // [45] mirrors the editable flag
        mc.anc_toggle = p[47] != 0;
        return mc;
    } else if (p.size() >= 40) {
        mc.editable = true;
        mc.configured = true;
        auto name_end = std::find(p.data() + 3, p.data() + 35, '\0');
        mc.name = std::string(reinterpret_cast<const char*>(p.data() + 3),
                              reinterpret_cast<const char*>(name_end));
        mc.cnc_level = p[35];
        mc.spatial = p[37];
        mc.wind_block = p[38] != 0;
        mc.anc_toggle = p[39] != 0;
        return mc;
    }
    return std::nullopt;
}

// ── QuietComfort Headphones / prince Mode Config Parser ────────────────────

inline std::optional<ModeConfig> parse_mode_config_prince(const std::vector<uint8_t>& p) {
    if (p.size() < 6) return std::nullopt;

    ModeConfig mc;
    mc.mode_idx = p[0];
    mc.prompt_b1 = p[1];
    mc.prompt_b2 = p[2];
    mc.anc_toggle = false;

    if (p.size() >= 47) {
        mc.editable = p[3] != 0;
        mc.configured = p[4] != 0;
        auto name_end = std::find(p.data() + 6, p.data() + 38, '\0');
        mc.name = std::string(reinterpret_cast<const char*>(p.data() + 6),
                              reinterpret_cast<const char*>(name_end));
        mc.cnc_level = p[42];
        mc.spatial = p[44];
        mc.wind_block = p[46] != 0;
        return mc;
    } else if (p.size() >= 39) {
        mc.editable = true;
        mc.configured = true;
        auto name_end = std::find(p.data() + 3, p.data() + 35, '\0');
        mc.name = std::string(reinterpret_cast<const char*>(p.data() + 3),
                              reinterpret_cast<const char*>(name_end));
        mc.cnc_level = p[35];
        mc.spatial = p[37];
        mc.wind_block = p[38] != 0;
        return mc;
    }
    return std::nullopt;
}

// ── QuietComfort Earbuds / lando Mode Config Parser ────────────────────────

/// 44-byte STATUS: name at [6..38]; the 6-byte tail is not understood and
/// SETGET on this firmware fails with a Length error, so only identity and
/// flags are read.
inline std::optional<ModeConfig> parse_mode_config_44(const std::vector<uint8_t>& p) {
    if (p.size() < 6) return std::nullopt;
    ModeConfig mc{};
    mc.mode_idx = p[0];
    mc.prompt_b1 = p[1];
    mc.prompt_b2 = p[2];
    const uint8_t* name_begin = p.data() + 6;
    const uint8_t* name_limit = p.data() + (p.size() >= 44 ? 38 : p.size());
    if (p.size() >= 44) {
        mc.editable = p[3] != 0;
        mc.configured = p[4] != 0;
    }
    auto name_end = std::find(name_begin, name_limit, '\0');
    mc.name = std::string(reinterpret_cast<const char*>(name_begin),
                          reinterpret_cast<const char*>(name_end));
    return mc;
}

// ── Mode Config Builder ─────────────────────────────────────────────────────

inline std::vector<uint8_t> build_mode_config_40(
    uint8_t mode_idx, const std::string& name, uint8_t cnc_level, uint8_t spatial,
    bool wind_block, bool anc_toggle, uint8_t prompt_b1 = 0, uint8_t prompt_b2 = 0)
{
    std::vector<uint8_t> payload;
    payload.reserve(40);
    payload.push_back(mode_idx);
    payload.push_back(prompt_b1);
    payload.push_back(prompt_b2);
    auto encoded = encode_mode_name(name);
    payload.insert(payload.end(), encoded.begin(), encoded.end());
    payload.push_back(cnc_level);
    payload.push_back(0); // auto_cnc
    payload.push_back(spatial);
    payload.push_back(wind_block ? 1 : 0);
    payload.push_back(anc_toggle ? 1 : 0);
    return payload;
}

inline std::vector<uint8_t> build_mode_config_39(
    uint8_t mode_idx, const std::string& name, uint8_t cnc_level, uint8_t spatial,
    bool wind_block, bool /*anc_toggle*/, uint8_t prompt_b1 = 0, uint8_t prompt_b2 = 0)
{
    std::vector<uint8_t> payload;
    payload.reserve(39);
    payload.push_back(mode_idx);
    payload.push_back(prompt_b1);
    payload.push_back(prompt_b2);
    auto encoded = encode_mode_name(name);
    payload.insert(payload.end(), encoded.begin(), encoded.end());
    payload.push_back(cnc_level);
    payload.push_back(0); // auto_cnc
    payload.push_back(spatial);
    payload.push_back(wind_block ? 1 : 0);
    return payload;
}

} // namespace bmap
