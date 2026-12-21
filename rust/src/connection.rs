//! High-level BMAP device connection.

use crate::device::*;
use crate::error::{BmapError, BmapResult};
use crate::protocol::{Operator, BmapResponse, bmap_packet, parse_all_responses};

use crate::transport::Transport;

/// High-level connection to a BMAP device.
/// The device name field is 32 bytes on every BMAP device seen so far.
pub const MAX_NAME_BYTES: usize = 31;

/// The Bose app (validateProductName) allows at most 26 bytes of UTF-8 and only
/// letters, digits, spaces and these four symbols.
pub const BOSE_MUSIC_MAX_NAME_BYTES: usize = 26;
pub const BOSE_MUSIC_NAME_SYMBOLS: [char; 4] = ['-', '\'', '\u{2018}', '\u{2019}'];

/// Whether the Bose app allows `c` in a name, from a subset of its rule.
///
/// The Bose app allows any Unicode letter or digit. bosectl allows ASCII
/// letters and digits and the Latin-1 and Latin Extended-A letters
/// (U+00C0-U+017F without the signs × and ÷), the same in all three
/// languages, so it never sends a name the Bose app would refuse.
fn is_bose_music_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == ' '
        || BOSE_MUSIC_NAME_SYMBOLS.contains(&c)
        || (('\u{C0}'..='\u{17F}').contains(&c) && c != '\u{D7}' && c != '\u{F7}')
}

/// Refuse a name the Bose app would not accept.
pub fn check_bose_music_name(name: &str) -> BmapResult<()> {
    if name.trim_matches(' ').is_empty() {
        return Err(BmapError::InvalidArg("Name must not be empty".into()));
    }
    if !name.chars().all(is_bose_music_name_char) {
        return Err(BmapError::InvalidArg(
            "Name may only have letters, digits, spaces and - ' \u{2018} \u{2019}".into()));
    }
    if name.len() > BOSE_MUSIC_MAX_NAME_BYTES {
        return Err(BmapError::InvalidArg(format!(
            "Name must be at most {} bytes of UTF-8", BOSE_MUSIC_MAX_NAME_BYTES)));
    }
    Ok(())
}

/// Fall back to `default` for an optional status field, except on a desync:
/// every later read on the same socket would be wrong too, so a snapshot
/// built from defaults would hide it.
fn or_default<V>(result: BmapResult<V>, default: V) -> BmapResult<V> {
    match result {
        Ok(v) => Ok(v),
        Err(e @ BmapError::Desync(_)) => Err(e),
        Err(_) => Ok(default),
    }
}

pub struct BmapConnection<T: Transport> {
    transport: T,
    config: DeviceConfig,
}

impl<T: Transport> BmapConnection<T> {
    /// Create a connection from a transport and device config.
    pub fn new(transport: T, config: DeviceConfig) -> Self {
        Self { transport, config }
    }

    /// Device configuration.
    pub fn config(&self) -> &DeviceConfig {
        &self.config
    }

    // ── Helpers ─────────────────────────────────────────────────────────────

    fn addr(&self, feature: Option<Addr>) -> BmapResult<Addr> {
        feature.ok_or_else(|| BmapError::Unsupported(
            format!("{} does not support this feature", self.config.info.name)
        ))
    }

    /// Pick the frame answering `addr` out of a received buffer.
    ///
    /// The buffer can hold more than the reply: an unsolicited STATUS, or a
    /// late frame such as the STATUS prince sends after acking START [31.3]
    /// with PROCESSING. Those are skipped. If frames arrived but none came
    /// from the requested address, the socket is out of step with the
    /// requests: after a reconnect it can still hold answers queued before
    /// the drop, and every read returns the previous request's answer.
    /// Parsing that as the right reply would surface plausible-looking wrong
    /// data, so return Desync instead.
    ///
    /// Returns `Ok(None)` when the buffer holds no valid frame at all.
    fn select_reply(&self, data: &[u8], addr: Addr) -> BmapResult<Option<BmapResponse>> {
        let frames = parse_all_responses(data);
        let first = frames.first().map(|f| (f.fblock, f.func));
        if let Some(frame) = frames.into_iter().find(|f| f.fblock == addr.0 && f.func == addr.1) {
            return Ok(Some(frame));
        }
        match first {
            Some((fblock, func)) => Err(BmapError::Desync(format!(
                "Response came from [{}.{}], expected [{}.{}]. Reopen the connection.",
                fblock, func, addr.0, addr.1
            ))),
            None => Ok(None),
        }
    }

    /// Validate a single reply: present, from the right address, not ERROR.
    ///
    /// Every single-reply path (GET, SETGET, START) goes through here so a
    /// truncated frame, a desynced socket or a device error surface the same
    /// way in all of them.
    fn check_reply(&self, data: &[u8], addr: Addr) -> BmapResult<BmapResponse> {
        let resp = self.select_reply(data, addr)?.ok_or_else(|| BmapError::Device {
            message: "Invalid or empty response".into(),
            code: 0,
        })?;
        self.check_error(&resp)?;
        Ok(resp)
    }

    fn get(&self, addr: Addr) -> BmapResult<Vec<u8>> {
        let pkt = bmap_packet(addr.0, addr.1, Operator::Get, &[]);
        let data = self.transport.send_recv(&pkt)?;
        Ok(self.check_reply(&data, addr)?.payload)
    }

    /// Refuse a write to an address the config marks read-only.
    fn check_writable(&self, addr: Addr) -> BmapResult<()> {
        if self.config.read_only.contains(&addr) {
            return Err(BmapError::Unsupported(format!(
                "{} can read [{}.{}] but bosectl does not write it yet: \
                 no write has been checked on this device",
                self.config.info.name, addr.0, addr.1)));
        }
        Ok(())
    }

    fn setget(&self, addr: Addr, payload: &[u8]) -> BmapResult<BmapResponse> {
        self.check_writable(addr)?;
        let pkt = bmap_packet(addr.0, addr.1, Operator::SetGet, payload);
        let data = self.transport.send_recv(&pkt)?;
        self.check_reply(&data, addr)
    }

    fn start(&self, addr: Addr, payload: &[u8]) -> BmapResult<BmapResponse> {
        let pkt = bmap_packet(addr.0, addr.1, Operator::Start, payload);
        let data = self.transport.send_recv(&pkt)?;
        self.check_reply(&data, addr)
    }

    /// Send START and drain all async responses.
    pub fn start_drain(&self, addr: Addr, payload: &[u8]) -> BmapResult<Vec<BmapResponse>> {
        let pkt = bmap_packet(addr.0, addr.1, Operator::Start, payload);
        let data = self.transport.send_recv_drain(&pkt)?;
        Ok(parse_all_responses(&data))
    }

    fn check_error(&self, resp: &BmapResponse) -> BmapResult<()> {
        if resp.op == Operator::Error && !resp.payload.is_empty() {
            let code = resp.payload[0];
            if code == 5 {
                return Err(BmapError::Auth(resp.fmt()));
            }
            return Err(BmapError::Device {
                message: resp.fmt(),
                code,
            });
        }
        Ok(())
    }

    // ── Read Operations ─────────────────────────────────────────────────────

    /// Battery percentage.
    pub fn battery(&self) -> BmapResult<u8> {
        Ok(self.battery_status()?.aggregate)
    }

    /// Aggregate and component levels from one battery response.
    pub fn battery_status(&self) -> BmapResult<BatteryStatus> {
        let addr = self.addr(self.config.battery)?;
        let payload = self.get(addr)?;
        if let Some(component_id) = self.config.battery_aggregate_id {
            let readings =
                parse_battery_readings(&payload).map_err(|message| BmapError::Device {
                    message: message.into(),
                    code: 0,
                })?;
            let sources = self.config.battery_aggregate_sources;
            let aggregate = readings
                .iter()
                .find(|reading| reading.component_id == component_id)
                .map(|reading| reading.level)
                // Aggregate missing or 0xFF: fall back to the lowest bud reading.
                .or_else(|| {
                    readings
                        .iter()
                        .filter(|reading| sources.contains(&reading.component_id))
                        .map(|reading| reading.level)
                        .min()
                })
                .ok_or_else(|| BmapError::Device {
                    message: format!(
                        "Battery response missing aggregate component {}",
                        component_id
                    ),
                    code: 0,
                })?;
            Ok(BatteryStatus {
                aggregate,
                readings,
            })
        } else {
            let aggregate = parse_battery(&payload).ok_or_else(|| BmapError::Device {
                message: "Empty battery response".into(),
                code: 0,
            })?;
            Ok(BatteryStatus {
                aggregate,
                readings: Vec::new(),
            })
        }
    }

    /// Component battery readings, when the device reports multiple cells.
    pub fn battery_readings(&self) -> BmapResult<Vec<BatteryReading>> {
        Ok(self.battery_status()?.readings)
    }

    /// Firmware version string.
    pub fn firmware(&self) -> BmapResult<String> {
        let addr = self.addr(self.config.firmware)?;
        let payload = self.get(addr)?;
        Ok(parse_firmware(&payload))
    }

    /// Device Bluetooth name.
    pub fn name(&self) -> BmapResult<String> {
        let addr = self.addr(self.config.product_name)?;
        let payload = self.get(addr)?;
        Ok(parse_product_name(&payload))
    }

    /// Current audio mode index.
    pub fn mode_idx(&self) -> BmapResult<u8> {
        let addr = self.addr(self.config.current_mode)?;
        let payload = self.get(addr)?;
        payload.first().copied().ok_or_else(|| BmapError::Device {
            message: "Empty mode response".into(), code: 0,
        })
    }

    /// Current audio mode name.
    pub fn mode(&self) -> BmapResult<String> {
        let idx = self.mode_idx()?;
        Ok(self.mode_name_from_idx(idx))
    }

    /// Resolve a mode index to a name without an extra GET.
    fn mode_name_from_idx(&self, idx: u8) -> String {
        for &(name, ref preset) in self.config.preset_modes {
            if preset.idx == idx {
                return name.to_string();
            }
        }
        // Try custom profiles if modes() is available
        if let Ok(modes) = self.modes() {
            if let Some(mc) = modes.iter().find(|m| m.mode_idx == idx) {
                return mc.name.clone();
            }
        }
        format!("custom({})", idx)
    }

    /// Noise cancellation (current, max) tuple.
    pub fn cnc(&self) -> BmapResult<(u8, u8)> {
        let addr = self.addr(self.config.cnc)?;
        let payload = self.get(addr)?;
        Ok(parse_cnc(&payload))
    }

    /// EQ bands.
    pub fn eq(&self) -> BmapResult<Vec<EqBand>> {
        let addr = self.addr(self.config.eq)?;
        let payload = self.get(addr)?;
        Ok(parse_eq(&payload))
    }

    /// Sidetone level name.
    pub fn sidetone(&self) -> BmapResult<&'static str> {
        let addr = self.addr(self.config.sidetone)?;
        let payload = self.get(addr)?;
        Ok(parse_sidetone(&payload))
    }

    /// Multipoint enabled.
    pub fn multipoint(&self) -> BmapResult<bool> {
        let addr = self.addr(self.config.multipoint)?;
        let payload = self.get(addr)?;
        Ok(parse_multipoint(&payload))
    }

    /// Active Noise Reduction mode (QC35: off/high/wind/low).
    pub fn anr(&self) -> BmapResult<&'static str> {
        let addr = self.addr(self.config.anr)?;
        let payload = self.get(addr)?;
        Ok(parse_anr(&payload))
    }

    /// Active audio source (none/bluetooth/auxiliary).
    pub fn source(&self) -> BmapResult<AudioSource> {
        let addr = self.addr(self.config.source)?;
        let payload = self.get(addr)?;
        Ok(parse_source(&payload))
    }

    /// Auto play/pause enabled.
    pub fn auto_pause(&self) -> BmapResult<bool> {
        let addr = self.addr(self.config.auto_pause)?;
        let payload = self.get(addr)?;
        Ok(parse_bool(&payload))
    }

    /// Auto-answer calls enabled.
    pub fn auto_answer(&self) -> BmapResult<bool> {
        let addr = self.addr(self.config.auto_answer)?;
        let payload = self.get(addr)?;
        Ok(parse_bool(&payload))
    }

    /// The three CNC steps the headphones' button cycles through
    /// (NC 700 [1.15]: [selected index, step, step, step]).
    pub fn cnc_presets(&self) -> BmapResult<[u8; 3]> {
        let p = self.get(self.addr(self.config.cnc_presets)?)?;
        if p.len() < 4 {
            return Err(BmapError::Device { message: "Invalid or empty response".into(), code: 0 });
        }
        Ok([p[1], p[2], p[3]])
    }

    /// Whether the headphones remember the last CNC level (NC 700 [1.14]).
    pub fn cnc_persist(&self) -> BmapResult<bool> {
        let payload = self.get(self.addr(self.config.cnc_persist)?)?;
        Ok(parse_bool(&payload))
    }

    /// Voice prompts (enabled, language_name).
    pub fn prompts(&self) -> BmapResult<(bool, &'static str)> {
        let addr = self.addr(self.config.voice_prompts)?;
        let payload = self.get(addr)?;
        Ok(parse_voice_prompts(&payload))
    }

    /// Button mapping.
    pub fn buttons(&self) -> BmapResult<ButtonMapping> {
        let addr = self.addr(self.config.buttons)?;
        let payload = self.get(addr)?;
        parse_buttons(&payload).ok_or_else(|| BmapError::Device {
            message: "Could not parse button config".into(), code: 0,
        })
    }

    /// Full device status.
    pub fn status(&self) -> BmapResult<DeviceStatus> {
        // Single GET for mode index, derive name without extra round trip.
        let (current_idx, current_name) = match self.mode_idx() {
            Ok(idx) => (idx, self.mode_name_from_idx(idx)),
            Err(e @ BmapError::Desync(_)) => return Err(e),
            Err(_) => (0, String::new()),
        };
        let (cnc_level, cnc_max) = or_default(self.cnc(), (0, 10))?;
        let (prompts_enabled, prompts_language) =
            or_default(self.prompts(), (false, "Unknown"))?;
        let battery = self.battery_status()?;

        Ok(DeviceStatus {
            battery: battery.aggregate,
            battery_readings: battery.readings,
            mode: current_name,
            mode_idx: current_idx,
            cnc_level,
            cnc_max,
            eq: or_default(self.eq(), Vec::new())?,
            name: or_default(self.name(), String::new())?,
            firmware: or_default(self.firmware(), String::new())?,
            sidetone: or_default(self.sidetone(), "off")?.to_string(),
            multipoint: or_default(self.multipoint(), false)?,
            auto_pause: or_default(self.auto_pause(), false)?,
            prompts_enabled,
            prompts_language: prompts_language.to_string(),
        })
    }

    /// All mode configurations. Returns vec of ModeConfig.
    pub fn modes(&self) -> BmapResult<Vec<ModeConfig>> {
        let addr = self.addr(self.config.get_all_modes)?;
        let mc_addr = self.addr(self.config.mode_config)?;
        let parser = self.config.parse_mode_config
            .ok_or_else(|| BmapError::Unsupported("Device has no mode config parser".into()))?;
        let responses = self.start_drain(addr, &[])?;
        let mut modes = Vec::new();
        for resp in &responses {
            if resp.fblock == mc_addr.0 && resp.func == mc_addr.1
                && resp.op == Operator::Status && resp.payload.len() >= 6
            {
                if let Some(config) = parser(&resp.payload) {
                    modes.push(config);
                }
            }
        }
        Ok(modes)
    }

    /// Check if the device supports a feature.
    pub fn has_feature(&self, name: &str) -> bool {
        match name {
            "battery" => self.config.battery.is_some(),
            "firmware" => self.config.firmware.is_some(),
            "product_name" => self.config.product_name.is_some(),
            "voice_prompts" => self.config.voice_prompts.is_some(),
            "cnc" => self.config.cnc.is_some(),
            "eq" => self.config.eq.is_some(),
            "buttons" => self.config.buttons.is_some(),
            "multipoint" => self.config.multipoint.is_some(),
            "sidetone" => self.config.sidetone.is_some(),
            "auto_pause" => self.config.auto_pause.is_some(),
            "auto_answer" => self.config.auto_answer.is_some(),
            "cnc_presets" => self.config.cnc_presets.is_some(),
            "cnc_persist" => self.config.cnc_persist.is_some(),
            "anr" => self.config.anr.is_some(),
            "routing" => self.config.routing.is_some(),
            "source" => self.config.source.is_some(),
            "audio_settings" => self.config.audio_settings.is_some(),
            "mode_config" => self.config.mode_config.is_some(),
            _ => false,
        }
    }

    // ── Write Operations ────────────────────────────────────────────────────

    /// Switch to a mode by name (preset or custom profile).
    pub fn set_mode(&self, name: &str, announce: bool) -> BmapResult<()> {
        let addr = self.addr(self.config.current_mode)?;

        // Check presets first
        let idx = if let Some(&(_, ref m)) = self.config.preset_modes.iter()
            .find(|&&(n, _)| n.eq_ignore_ascii_case(name))
        {
            m.idx
        } else {
            // Look up custom profiles
            let modes = self.modes()?;
            modes.iter()
                .find(|m| m.name.eq_ignore_ascii_case(name))
                .map(|m| m.mode_idx)
                .ok_or_else(|| BmapError::InvalidArg(format!("Unknown mode: {}", name)))?
        };

        let resp = self.start(addr, &[idx, if announce { 1 } else { 0 }])?;
        // Some firmware (QC Headphones "prince") acks START [31.3] with
        // PROCESSING and applies the switch asynchronously.
        if !matches!(resp.op, Operator::Result | Operator::Processing) {
            return Err(BmapError::Device { message: "Mode switch failed".into(), code: 0 });
        }
        Ok(())
    }

    /// Set Active Noise Reduction mode (QC35: off/high/wind/low).
    pub fn set_anr(&self, level: &str) -> BmapResult<()> {
        let addr = self.addr(self.config.anr)?;
        let val = match level {
            "off" => 0u8,
            "high" => 1,
            "wind" => 2,
            "low" => 3,
            _ => return Err(BmapError::InvalidArg("ANR: off, high, wind, low".into())),
        };
        self.setget(addr, &[val])?;
        Ok(())
    }

    /// Set noise cancellation level (0-10).
    ///
    /// Scale is inverted: 0 = max ANC, 10 = most ambient pass-through.
    /// Only audible when ANC is on and wind block is off.
    pub fn set_cnc(&self, level: u8) -> BmapResult<()> {
        if level > 10 {
            return Err(BmapError::InvalidArg("CNC level must be 0-10".into()));
        }
        if self.anc_in_cnc() {
            // ANC stays as it was; see cnc_write_with_anc_on.
            let (_, enabled) = self.cnc_step_and_flag()?;
            return self.cnc_write_with_anc_on(level, enabled, || Ok(()));
        }
        if self.config.cnc_direct_setget {
            let addr = self.addr(self.config.cnc)?;
            self.setget(addr, &[level, 1])?;
            return Ok(());
        }
        self.update_audio_settings(Some(level), None, None, None)
    }

    /// Set the three CNC steps the button cycles through (0-10 each).
    ///
    /// Writing [1.15] makes the headphones switch to the selected preset, so
    /// the selected index is the preset equal to the current CNC step (else
    /// the first), and [1.5] is then written back to keep CNC as it was.
    /// The NC 700 refuses a [1.15] write while ANC is off (ERROR InvalidData),
    /// so the write runs with ANC on (see cnc_write_with_anc_on).
    pub fn set_cnc_presets(&self, first: u8, second: u8, third: u8) -> BmapResult<()> {
        let steps = [first, second, third];
        if steps.iter().any(|&s| s > 10) {
            return Err(BmapError::InvalidArg("CNC preset must be 0-10".into()));
        }
        let presets = self.addr(self.config.cnc_presets)?;
        self.check_writable(presets)?;
        let (step, enabled) = self.cnc_step_and_flag()?;
        let selected = steps.iter().position(|&s| s == step).unwrap_or(0) as u8;
        self.cnc_write_with_anc_on(step, enabled, || {
            self.setget(presets, &[selected, first, second, third]).map(|_| ())
        })
    }

    /// Set whether the headphones remember the last CNC level.
    pub fn set_cnc_persist(&self, enabled: bool) -> BmapResult<()> {
        let addr = self.addr(self.config.cnc_persist)?;
        self.setget(addr, &[if enabled { 1 } else { 0 }])?;
        Ok(())
    }

    /// Set spatial audio mode ("off"=0, "room"=1, "head"=2).
    pub fn set_spatial(&self, mode: &str) -> BmapResult<()> {
        let spatial = match mode {
            "off" => 0u8,
            "room" => 1,
            "head" => 2,
            _ => return Err(BmapError::InvalidArg("Spatial: off, room, head".into())),
        };
        self.update_audio_settings(None, Some(spatial), None, None)
    }

    /// Toggle Active Noise Cancellation on/off.
    pub fn set_anc(&self, enabled: bool) -> BmapResult<()> {
        if self.anc_in_cnc() {
            let addr = self.addr(self.config.cnc)?;
            let (step, was_on) = self.cnc_step_and_flag()?;
            if !enabled {
                self.setget(addr, &[step, 0])?;
                return Ok(());
            }
            // Switching ANC on ignores the step and recalls the selected
            // preset, so the step is written again once ANC is on.
            if !was_on {
                self.setget(addr, &[step, 1])?;
            }
            self.setget(addr, &[step, 1])?;
            return Ok(());
        }
        self.update_audio_settings(None, None, None, Some(enabled))
    }

    /// Whether ANC on/off is bit 0 of CNC [1.5]'s flags byte
    /// ([steps, step, flags]), as on the NC 700 (config `anc_in_cnc`).
    fn anc_in_cnc(&self) -> bool {
        self.config.anc_in_cnc
    }

    /// Current CNC step and ANC enabled (flags bit 0) from CNC [1.5].
    fn cnc_step_and_flag(&self) -> BmapResult<(u8, bool)> {
        let p = self.get(self.addr(self.config.cnc)?)?;
        if p.len() < 3 {
            return Err(BmapError::Device { message: "Invalid or empty response".into(), code: 0 });
        }
        Ok((p[1], p[2] & 0x01 != 0))
    }

    /// Run `write` with ANC on, then leave CNC at `step` and ANC as `enabled`.
    ///
    /// A [1.5] write that switches ANC on or off ignores its step: switching
    /// on recalls the selected preset, switching off keeps the step. So with
    /// ANC off, ANC is switched on first, the step is written while ANC is on,
    /// and ANC is switched off again, also when `write` fails.
    fn cnc_write_with_anc_on<F>(&self, step: u8, enabled: bool, write: F) -> BmapResult<()>
    where
        F: FnOnce() -> BmapResult<()>,
    {
        let cnc = self.addr(self.config.cnc)?;
        let ready = if enabled {
            Ok(())
        } else {
            self.setget(cnc, &[step, 1]).map(|_| ())
        };
        // Result::and evaluates the restoration even after a failed write
        // and keeps the first error. Never repeat a failed enable.
        let result = ready.and_then(|_| {
            write().and(self.setget(cnc, &[step, 1]).map(|_| ()))
        });
        if enabled {
            result
        } else {
            result.and(self.setget(cnc, &[step, 0]).map(|_| ()))
        }
    }

    /// Toggle Wind Block on/off.
    pub fn set_wind(&self, enabled: bool) -> BmapResult<()> {
        self.update_audio_settings(None, None, Some(enabled), None)
    }

    /// Read current audio settings as 5-tuple: (cnc, auto_cnc, spatial, wind, anc).
    pub fn audio_settings(&self) -> BmapResult<(u8, u8, u8, u8, u8)> {
        if let Some(addr) = self.config.audio_settings {
            let p = self.get(addr)?;
            Ok((
                p.first().copied().unwrap_or(0),
                p.get(1).copied().unwrap_or(0),
                p.get(2).copied().unwrap_or(0),
                p.get(3).copied().unwrap_or(1),
                p.get(4).copied().unwrap_or(1),
            ))
        } else if self.anc_in_cnc() {
            let (step, enabled) = self.cnc_step_and_flag()?;
            Ok((step, 0, 0, 0, enabled as u8))
        } else {
            let mc = self.current_mode_config()?;
            Ok((
                mc.cnc_level,
                0,
                mc.spatial,
                if mc.wind_block { 1 } else { 0 },
                if mc.anc_toggle { 1 } else { 0 },
            ))
        }
    }

    fn update_audio_settings(&self, cnc: Option<u8>, spatial: Option<u8>,
                              wind: Option<bool>, anc: Option<bool>) -> BmapResult<()> {
        if let Some(addr) = self.config.audio_settings {
            let cur = self.get(addr)?;
            let payload = [
                cnc.unwrap_or(cur.first().copied().unwrap_or(0)),
                cur.get(1).copied().unwrap_or(0),  // auto_cnc
                spatial.unwrap_or(cur.get(2).copied().unwrap_or(0)),
                wind.map(|b| if b { 1 } else { 0 }).unwrap_or(cur.get(3).copied().unwrap_or(1)),
                anc.map(|b| if b { 1 } else { 0 }).unwrap_or(cur.get(4).copied().unwrap_or(1)),
            ];
            self.setget(addr, &payload)?;
            Ok(())
        } else {
            self.addr(self.config.mode_config)?;
            self.update_current_mode_config(cnc, spatial, wind, anc)
        }
    }

    /// Toggle voice prompts. Preserves current language.
    pub fn set_prompts(&self, enabled: bool) -> BmapResult<()> {
        let addr = self.addr(self.config.voice_prompts)?;
        self.check_writable(addr)?;
        let payload = self.get(addr)?;
        let lang = payload.first().map_or(0, |b| b & 0x1F);
        let byte0 = ((if enabled { 1u8 } else { 0 }) << 5) | lang;
        self.setget(addr, &[byte0])?;
        Ok(())
    }

    /// Toggle auto-answer calls.
    pub fn set_auto_answer(&self, enabled: bool) -> BmapResult<()> {
        let addr = self.addr(self.config.auto_answer)?;
        self.setget(addr, &[if enabled { 1 } else { 0 }])?;
        Ok(())
    }

    /// Set EQ bands (-10 to +10 each).
    pub fn set_eq(&self, bass: i8, mid: i8, treble: i8) -> BmapResult<()> {
        for &val in &[bass, mid, treble] {
            if val < -10 || val > 10 {
                return Err(BmapError::InvalidArg("EQ values must be -10 to +10".into()));
            }
        }
        let addr = self.addr(self.config.eq)?;
        for (band_id, val) in [(0u8, bass), (1, mid), (2, treble)] {
            self.setget(addr, &[val as u8, band_id])?;
        }
        Ok(())
    }

    /// Set device name. A device with `bose_music_names` takes only names the
    /// Bose app accepts (`check_bose_music_name`).
    pub fn set_name(&self, name: &str) -> BmapResult<()> {
        if self.config.bose_music_names {
            check_bose_music_name(name)?;
        }
        if name.len() > MAX_NAME_BYTES {
            return Err(BmapError::InvalidArg(format!(
                "Name must be at most {} bytes of UTF-8", MAX_NAME_BYTES)));
        }
        let addr = self.addr(self.config.product_name)?;
        self.setget(addr, name.as_bytes())?;
        Ok(())
    }

    /// Toggle multipoint.
    pub fn set_multipoint(&self, enabled: bool) -> BmapResult<()> {
        let addr = self.addr(self.config.multipoint)?;
        self.setget(addr, &[if enabled { 1 } else { 0 }])?;
        Ok(())
    }

    /// Toggle auto play/pause.
    pub fn set_auto_pause(&self, enabled: bool) -> BmapResult<()> {
        let addr = self.addr(self.config.auto_pause)?;
        self.setget(addr, &[if enabled { 1 } else { 0 }])?;
        Ok(())
    }

    /// Set sidetone level.
    pub fn set_sidetone(&self, level: &str) -> BmapResult<()> {
        let addr = self.addr(self.config.sidetone)?;
        let val = match level {
            "off" => 0u8,
            "high" => 1,
            "medium" | "med" => 2,
            "low" => 3,
            _ => return Err(BmapError::InvalidArg("Sidetone: off, low, medium, high".into())),
        };
        self.setget(addr, &[1, val])?;
        Ok(())
    }

    /// Power off device.
    pub fn power_off(&self) -> BmapResult<()> {
        let addr = self.addr(self.config.power)?;
        self.start(addr, &[0x00])?;
        Ok(())
    }

    /// Remap a button action via SETGET [1.9].
    pub fn set_buttons(&self, button_id: u8, event: u8, action: u8) -> BmapResult<ButtonMapping> {
        let addr = self.addr(self.config.buttons)?;
        let payload = build_buttons(button_id, event, action);
        let resp = self.setget(addr, &payload)?;
        parse_buttons(&resp.payload).ok_or_else(|| BmapError::Device {
            message: "Could not parse button remap response".into(), code: 0,
        })
    }

    /// Switch active audio to a paired BT device by MAC address.
    pub fn route(&self, mac: &str) -> BmapResult<()> {
        let addr = self.addr(self.config.routing)?;
        let payload = build_routing(mac)
            .map_err(|e| BmapError::InvalidArg(e))?;
        self.start(addr, &payload)?;
        Ok(())
    }

    /// Enter pairing mode.
    pub fn pair(&self) -> BmapResult<()> {
        let addr = self.addr(self.config.pairing)?;
        self.start(addr, &[0x01])?;
        Ok(())
    }

    // ── Profile Management ────────────────────────────────────────────────

    /// Create a custom profile in the first available slot. Returns slot index.
    pub fn create_profile(&self, name: &str, cnc_level: u8, spatial: u8,
                          wind_block: bool, anc_toggle: bool) -> BmapResult<u8> {
        let modes = self.modes()?;
        self.refuse_preset_name(name, &modes)?;
        let slot = self.find_free_slot(&modes)?;
        self.write_mode(slot, name, cnc_level, spatial, wind_block, anc_toggle, 0, 0)?;
        Ok(slot)
    }

    /// Delete a custom profile by name.
    pub fn delete_profile(&self, name: &str) -> BmapResult<()> {
        let modes = self.modes()?;
        // Prefer an editable slot: a custom profile may share a preset's name,
        // and matching the preset first makes that profile undeletable.
        let mc = modes.iter()
            .find(|m| m.editable && m.name.eq_ignore_ascii_case(name))
            .or_else(|| modes.iter().find(|m| m.name.eq_ignore_ascii_case(name)))
            .ok_or_else(|| BmapError::InvalidArg(format!("Profile '{}' not found", name)))?;
        if !mc.editable {
            return Err(BmapError::InvalidArg(format!("Cannot delete preset '{}'", name)));
        }
        self.write_mode(mc.mode_idx, "None", 0, 0, false, false, 0, 0)?;
        Ok(())
    }

    /// Send raw bytes. Returns all responses.
    pub fn send_raw(&self, data: &[u8]) -> BmapResult<Vec<BmapResponse>> {
        let resp = self.transport.send_recv_drain(data)?;
        Ok(parse_all_responses(&resp))
    }

    // ── Internal Helpers ────────────────────────────────────────────────────

    /// Refuse a custom profile name that matches a preset (any case).
    ///
    /// Mode switching resolves preset names first, so a custom profile named
    /// like a preset can never be selected by name.
    fn refuse_preset_name(&self, name: &str, modes: &[ModeConfig]) -> BmapResult<()> {
        let wanted = name.trim();
        let is_preset = self.config.preset_modes.iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(wanted))
            || modes.iter()
                .any(|m| !m.editable && m.name.trim().eq_ignore_ascii_case(wanted));
        if is_preset {
            return Err(BmapError::InvalidArg(format!(
                "'{}' is a preset mode name; choose a different profile name", name)));
        }
        Ok(())
    }

    fn find_free_slot(&self, modes: &[ModeConfig]) -> BmapResult<u8> {
        // A slot is free when its name is the "None" sentinel or blank. The
        // `configured` bit is not part of the test: firmware sets it on first
        // write and never clears it, so a deleted slot keeps it and would
        // otherwise stay unusable. Same rule as the Python and C++ libraries.
        for &slot in self.config.editable_slots {
            match modes.iter().find(|m| m.mode_idx == slot) {
                Some(m) if m.name.trim().is_empty() => return Ok(slot),
                Some(m) if m.name.trim().eq_ignore_ascii_case("none") => return Ok(slot),
                None => return Ok(slot),
                _ => continue,
            }
        }
        Err(BmapError::Device {
            message: "No free profile slot available".into(), code: 0,
        })
    }

    fn current_mode_config(&self) -> BmapResult<ModeConfig> {
        let idx = self.mode_idx()?;
        let modes = self.modes()?;
        modes.into_iter()
            .find(|m| m.mode_idx == idx)
            .ok_or_else(|| BmapError::Device {
                message: "Current mode config not available".into(), code: 0,
            })
    }

    fn update_current_mode_config(&self, cnc: Option<u8>, spatial: Option<u8>,
                                  wind: Option<bool>, anc: Option<bool>) -> BmapResult<()> {
        if anc.is_some() && !self.config.supports_anc_toggle {
            return Err(BmapError::Unsupported(
                "Device does not expose an ANC on/off toggle".into()
            ));
        }
        let mut mc = self.current_mode_config()?;
        if !mc.editable {
            return Err(BmapError::Unsupported(
                format!("Current mode '{}' is not editable on this device", mc.name)
            ));
        }
        if let Some(v) = cnc { mc.cnc_level = v; }
        if let Some(v) = spatial { mc.spatial = v; }
        if let Some(v) = wind { mc.wind_block = v; }
        if let Some(v) = anc { mc.anc_toggle = v; }
        self.write_mode(
            mc.mode_idx, &mc.name, mc.cnc_level, mc.spatial,
            mc.wind_block, mc.anc_toggle, mc.prompt_b1, mc.prompt_b2,
        )
    }

    fn write_mode(&self, slot: u8, name: &str, cnc_level: u8, spatial: u8,
                   wind_block: bool, anc_toggle: bool, prompt_b1: u8, prompt_b2: u8)
                   -> BmapResult<()> {
        let addr = self.addr(self.config.mode_config)?;
        let builder = self.config.build_mode_config
            .ok_or_else(|| BmapError::Unsupported("Device has no mode config builder".into()))?;
        let payload = builder(
            slot, name, cnc_level, spatial, wind_block, anc_toggle, prompt_b1, prompt_b2,
        );
        let data = self.transport.send_recv_drain(
            &bmap_packet(addr.0, addr.1, Operator::SetGet, &payload)
        )?;
        let responses = parse_all_responses(&data);
        if !responses.iter().any(|r| r.op == Operator::Status) {
            return Err(BmapError::Device { message: "Mode config write failed".into(), code: 0 });
        }
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices;
    use std::collections::HashMap;
    use std::cell::RefCell;

    /// Mock transport that returns canned responses keyed by (fblock, func).
    struct MockTransport {
        responses: HashMap<(u8, u8), Vec<u8>>,
        sent: RefCell<Vec<Vec<u8>>>,
    }

    impl MockTransport {
        fn new() -> Self {
            Self { responses: HashMap::new(), sent: RefCell::new(Vec::new()) }
        }

        fn add(&mut self, fblock: u8, func: u8, op: u8, payload: &[u8]) {
            let mut resp = vec![fblock, func, op, payload.len() as u8];
            resp.extend_from_slice(payload);
            self.responses.insert((fblock, func), resp);
        }
    }

    impl Transport for MockTransport {
        fn send_recv(&self, packet: &[u8]) -> BmapResult<Vec<u8>> {
            self.sent.borrow_mut().push(packet.to_vec());
            let key = (packet[0], packet[1]);
            self.responses.get(&key).cloned()
                .ok_or_else(|| BmapError::Device {
                    message: format!("No mock for {:?}", key), code: 4,
                })
        }

        fn send_recv_drain(&self, packet: &[u8]) -> BmapResult<Vec<u8>> {
            self.send_recv(packet)
        }
    }

    fn mock_qc_ultra2() -> BmapConnection<MockTransport> {
        let mut t = MockTransport::new();
        // Real capture data
        t.add(2, 2, 0x03, &[80, 0xff, 0xff, 0x00]);          // battery 80%
        t.add(0, 5, 0x03, b"8.2.20+g34cf029");                // firmware
        t.add(1, 2, 0x03, b"\x00Fargo");                      // name
        t.add(1, 5, 0x03, &[0x0b, 0x07, 0x03]);               // cnc 7/10
        t.add(1, 7, 0x03, &[0xf6,0x0a,0x03,0x00, 0xf6,0x0a,0xfe,0x01, 0xf6,0x0a,0xfa,0x02]); // eq
        t.add(1, 10, 0x03, &[0x07]);                           // multipoint on
        t.add(1, 11, 0x03, &[0x01, 0x02, 0x0f]);              // sidetone medium
        t.add(1, 24, 0x03, &[0x01]);                           // auto_pause on
        t.add(1, 27, 0x03, &[0x01]);                           // auto_answer on
        t.add(1, 3, 0x03, &[0x21,0,0,0x81,2,0,0]);            // prompts on, US English
        t.add(31, 3, 0x03, &[0x00]);                           // current mode: quiet
        t.add(1, 9, 0x03, &[0x80,0x09,0x0e,0x00,0x09,0x40,0x02]); // buttons
        BmapConnection::new(t, devices::qc_ultra2())
    }

    #[test]
    fn test_battery() {
        assert_eq!(mock_qc_ultra2().battery().unwrap(), 80);
    }

    #[test]
    fn test_qc_ultra_refuses_prompt_write_before_sending() {
        let dev = BmapConnection::new(MockTransport::new(), devices::qc_ultra());
        assert!(matches!(dev.set_prompts(false), Err(BmapError::Unsupported(_))));
        assert!(dev.transport.sent.borrow().is_empty());
    }

    fn nc700_with(responses: &[(u8, u8, &[u8])]) -> BmapConnection<MockTransport> {
        let mut t = MockTransport::new();
        for &(fblock, func, payload) in responses {
            t.add(fblock, func, 0x03, payload);
        }
        BmapConnection::new(t, devices::nc700())
    }

    fn get_pkt(fblock: u8, func: u8) -> Vec<u8> {
        bmap_packet(fblock, func, Operator::Get, &[])
    }

    fn setget_pkt(fblock: u8, func: u8, payload: &[u8]) -> Vec<u8> {
        bmap_packet(fblock, func, Operator::SetGet, payload)
    }

    #[test]
    fn test_nc700_set_cnc_with_anc_on_is_one_write() {
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x05, 0x01])]);
        dev.set_cnc(5).unwrap();
        assert_eq!(*dev.transport.sent.borrow(), vec![get_pkt(1, 5), setget_pkt(1, 5, &[5, 1])]);
    }

    #[test]
    fn test_nc700_set_cnc_with_anc_off_keeps_anc_off() {
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x02, 0x00])]);
        dev.set_cnc(4).unwrap();
        assert_eq!(*dev.transport.sent.borrow(), vec![
            get_pkt(1, 5),
            setget_pkt(1, 5, &[4, 1]),
            setget_pkt(1, 5, &[4, 1]),
            setget_pkt(1, 5, &[4, 0]),
        ]);
    }

    #[test]
    fn test_nc700_anc_state_masks_flags_bit_0() {
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x05, 0x02])]);
        assert_eq!(dev.audio_settings().unwrap(), (5, 0, 0, 0, 0));
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x05, 0x03])]);
        assert_eq!(dev.audio_settings().unwrap().4, 1);
    }

    #[test]
    fn test_nc700_set_anc_writes_current_step_and_flag() {
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x03, 0x01])]);
        dev.set_anc(false).unwrap();
        assert_eq!(*dev.transport.sent.borrow(), vec![get_pkt(1, 5), setget_pkt(1, 5, &[3, 0])]);
    }

    #[test]
    fn test_nc700_set_anc_on_from_off_keeps_the_step() {
        // On hardware, [4, 1] with ANC off answered 0b 03 01: switching on
        // recalled preset 0 (step 3) instead of step 4.
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x04, 0x00])]);
        dev.set_anc(true).unwrap();
        assert_eq!(*dev.transport.sent.borrow(), vec![
            get_pkt(1, 5),
            setget_pkt(1, 5, &[4, 1]),
            setget_pkt(1, 5, &[4, 1]),
        ]);
    }

    #[test]
    fn test_nc700_set_anc_on_when_on_is_one_write() {
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x04, 0x01])]);
        dev.set_anc(true).unwrap();
        assert_eq!(*dev.transport.sent.borrow(), vec![get_pkt(1, 5), setget_pkt(1, 5, &[4, 1])]);
    }

    #[test]
    fn test_set_cnc_presets_refuses_read_only_before_sending() {
        let mut config = devices::nc700();
        config.read_only = &[Addr(1, 15)];
        let mut t = MockTransport::new();
        t.add(1, 5, 0x03, &[0x0b, 0x02, 0x00]);
        let dev = BmapConnection::new(t, config);
        assert!(matches!(dev.set_cnc_presets(0, 5, 10), Err(BmapError::Unsupported(_))));
        assert!(dev.transport.sent.borrow().is_empty());
    }

    #[test]
    fn test_nc700_set_cnc_presets_with_anc_on_selects_current_step() {
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x05, 0x01]), (1, 15, &[1, 0, 5, 10])]);
        dev.set_cnc_presets(0, 5, 10).unwrap();
        assert_eq!(*dev.transport.sent.borrow(), vec![
            get_pkt(1, 5),
            setget_pkt(1, 15, &[1, 0, 5, 10]),
            setget_pkt(1, 5, &[5, 1]),
        ]);
    }

    #[test]
    fn test_nc700_set_cnc_presets_restores_anc_off_when_the_write_fails() {
        // No [1.15] mock: the write fails with a device error.
        let dev = nc700_with(&[(1, 5, &[0x0b, 0x02, 0x00])]);
        assert!(matches!(dev.set_cnc_presets(0, 5, 10), Err(BmapError::Device { .. })));
        let sent = dev.transport.sent.borrow();
        assert_eq!(sent[sent.len() - 2..], [setget_pkt(1, 5, &[2, 1]), setget_pkt(1, 5, &[2, 0])]);
    }

    #[test]
    fn test_nc700_set_cnc_presets_refuses_out_of_range_before_sending() {
        let dev = nc700_with(&[]);
        assert!(matches!(dev.set_cnc_presets(0, 5, 11), Err(BmapError::InvalidArg(_))));
        assert!(dev.transport.sent.borrow().is_empty());
    }

    #[test]
    fn test_nc700_cnc_presets_and_persist() {
        let dev = nc700_with(&[(1, 15, &[0, 3, 4, 9]), (1, 14, &[0])]);
        assert_eq!(dev.cnc_presets().unwrap(), [3, 4, 9]);
        assert!(!dev.cnc_persist().unwrap());
        dev.set_cnc_persist(true).unwrap();
        assert_eq!(dev.transport.sent.borrow().last().unwrap(), &setget_pkt(1, 14, &[1]));
    }

    #[test]
    fn test_anc_in_cnc_only_on_nc700() {
        for name in ["qc_ultra2", "qc_ultra2_earbuds", "qc35", "qc_prince", "qc_earbuds", "qc45", "ultra_open"] {
            assert!(!devices::get_device(name).unwrap().anc_in_cnc, "{}", name);
        }
        assert!(devices::nc700().anc_in_cnc);
    }

    #[test]
    fn test_nc700_refuses_multipoint_write_before_sending() {
        let dev = BmapConnection::new(MockTransport::new(), devices::nc700());
        let r = dev.set_multipoint(true);
        assert!(matches!(r, Err(BmapError::Unsupported(ref m)) if m.contains("does not write it yet")),
                "{:?}", r);
        assert!(dev.transport.sent.borrow().is_empty());
    }

    // Writes checked on the 700 with bosectl; each reply is the 700's own.
    #[test]
    fn test_nc700_writes_send_the_checked_packets() {
        let mut t = MockTransport::new();
        t.add(1, 2, 0x03, b"\x00Test 700");
        t.add(1, 7, 0x03, &[0xf6,0x0a,0x01,0x00, 0xf6,0x0a,0x00,0x01, 0xf6,0x0a,0x00,0x02]);
        t.add(1, 11, 0x03, &[0x01, 0x03, 0x0f]);
        let dev = BmapConnection::new(t, devices::nc700());
        dev.set_name("Test 700").unwrap();
        dev.set_eq(1, 0, 0).unwrap();
        dev.set_sidetone("low").unwrap();
        let mut name = vec![1, 2, 2, 8];
        name.extend_from_slice(b"Test 700");
        assert_eq!(*dev.transport.sent.borrow(), vec![
            name,
            vec![1, 7, 2, 2, 1, 0], vec![1, 7, 2, 2, 0, 1], vec![1, 7, 2, 2, 0, 2],
            vec![1, 11, 2, 2, 1, 3],
        ]);
    }

    // The Bose app's name check. The owner of a 700 tried these in the Bose
    // app: 27 digits were too long, and so were 14 "é" (28 bytes).
    // In a separate test, the Bose app refused a name with an emoji.
    #[test]
    fn test_nc700_names_the_bose_app_accepts_are_sent() {
        for name in ["1".repeat(26), "é".repeat(13), "User's NC-700".into(), "User\u{2019}s NC-700".into()] {
            let mut t = MockTransport::new();
            let mut reply = vec![0];
            reply.extend_from_slice(name.as_bytes());
            t.add(1, 2, 0x03, &reply);
            let dev = BmapConnection::new(t, devices::nc700());
            dev.set_name(&name).unwrap();
            assert_eq!(dev.transport.sent.borrow().len(), 1, "{}", name);
        }
    }

    #[test]
    fn test_nc700_names_the_bose_app_refuses_are_not_sent() {
        let cases = [
            ("1".repeat(27), "at most 26 bytes"),
            ("é".repeat(14), "at most 26 bytes"),
            ("\u{1F601}".into(), "letters, digits"),
            ("Mine!".into(), "letters, digits"),
            ("a\tb".into(), "letters, digits"),
            ("\u{65e5}\u{672c}".into(), "letters, digits"),
            ("   ".into(), "empty"),
            ("".into(), "empty"),
        ];
        for (name, problem) in cases {
            let dev = BmapConnection::new(MockTransport::new(), devices::nc700());
            let r = dev.set_name(&name);
            assert!(matches!(r, Err(BmapError::InvalidArg(ref m)) if m.contains(problem)), "{:?}: {:?}", name, r);
            assert!(dev.transport.sent.borrow().is_empty());
        }
    }

    #[test]
    fn test_other_devices_keep_31_bytes_and_any_character() {
        let mut t = MockTransport::new();
        t.add(1, 2, 0x03, b"\x00Party! #1");
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        dev.set_name("Party! #1").unwrap();
        assert_eq!(dev.transport.sent.borrow().len(), 1);
    }

    #[test]
    fn test_battery_rejects_empty_response() {
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.battery(), Err(BmapError::Device { message, .. })
            if message.contains("Empty battery response")));
    }

    #[test]
    fn test_battery_rejects_invalid_frame() {
        let mut t = MockTransport::new();
        t.responses.insert((2, 2), vec![2, 2, 0x08, 0]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.battery(), Err(BmapError::Device { message, .. })
            if message.contains("Invalid or empty response")));
    }

    #[test]
    fn test_battery_readings() {
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[
            0x50,0xff,0xff,0x03, 0x3c,0xff,0xff,0x01,
            0x3c,0xff,0xff,0x02, 0x46,0xff,0xff,0x04,
        ]);
        let dev = BmapConnection::new(t, devices::qc_ultra2_earbuds());
        let battery = dev.battery_status().unwrap();
        assert_eq!(battery.readings, vec![
            BatteryReading { component_id: 3, level: 80 },
            BatteryReading { component_id: 1, level: 60 },
            BatteryReading { component_id: 2, level: 60 },
            BatteryReading { component_id: 4, level: 70 },
        ]);
        assert_eq!(battery.aggregate, 70);
        assert_eq!(dev.transport.sent.borrow().len(), 1);
    }

    fn earbuds_battery_fixture() -> Vec<u8> {
        let text = include_str!(
            "../../fixtures/packets/qc-ultra2-earbuds/battery-status.hex"
        )
        .trim();
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn fixture_bud_readings() -> Vec<BatteryReading> {
        vec![
            BatteryReading { component_id: 1, level: 60 },
            BatteryReading { component_id: 2, level: 60 },
            BatteryReading { component_id: 3, level: 80 },
        ]
    }

    #[test]
    fn test_battery_falls_back_to_lowest_bud_without_aggregate() {
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[
            0x3c,0xff,0xff,0x01, 0x50,0xff,0xff,0x02,
            0x28,0xff,0xff,0x03,
        ]);
        let dev = BmapConnection::new(t, devices::qc_ultra2_earbuds());
        // Case (3) is lower but is not a bud; right bud (1) is the lowest.
        assert_eq!(dev.battery().unwrap(), 60);
    }

    #[test]
    fn test_battery_rejects_response_without_valid_buds() {
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[
            0xff,0xff,0xff,0x01, 0xff,0xff,0xff,0x02,
            0xff,0xff,0xff,0x04, 0x28,0xff,0xff,0x03,
        ]);
        let dev = BmapConnection::new(t, devices::qc_ultra2_earbuds());
        assert!(matches!(dev.battery(), Err(BmapError::Device { message, .. })
            if message.contains("aggregate component 4")));
    }

    #[test]
    fn test_status_falls_back_when_fixture_aggregate_is_invalid() {
        let mut payload = earbuds_battery_fixture();
        for record in payload.chunks_exact_mut(4) {
            if record[3] == 4 {
                record[0] = 0xff;
            }
        }
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &payload);
        let status = BmapConnection::new(t, devices::qc_ultra2_earbuds()).status().unwrap();
        assert_eq!(status.battery, 60);
        assert_eq!(status.battery_readings, fixture_bud_readings());
    }

    #[test]
    fn test_status_falls_back_when_fixture_aggregate_is_absent() {
        let payload: Vec<u8> = earbuds_battery_fixture()
            .chunks_exact(4)
            .filter(|record| record[3] != 4)
            .flatten()
            .copied()
            .collect();
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &payload);
        let status = BmapConnection::new(t, devices::qc_ultra2_earbuds()).status().unwrap();
        assert_eq!(status.battery, 60);
        assert_eq!(status.battery_readings, fixture_bud_readings());
    }

    #[test]
    fn test_status_rejects_battery_without_valid_readings() {
        // A failed read must not surface as a measured 0%.
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[
            0xff,0xff,0xff,0x01, 0xff,0xff,0xff,0x02,
            0xff,0xff,0xff,0x04, 0xff,0xff,0xff,0x03,
        ]);
        t.add(31, 3, 0x03, &[0x01]);
        let dev = BmapConnection::new(t, devices::qc_ultra2_earbuds());
        assert!(matches!(dev.status(), Err(BmapError::Device { message, .. })
            if message.contains("aggregate component 4")));
    }

    #[test]
    fn test_status_uses_one_battery_response() {
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[
            0x50,0xff,0xff,0x03, 0x3c,0xff,0xff,0x01,
            0x46,0xff,0xff,0x04, 0x3c,0xff,0xff,0x02,
        ]);
        let dev = BmapConnection::new(t, devices::qc_ultra2_earbuds());
        let status = dev.status().unwrap();
        assert_eq!(status.battery, 70);
        assert_eq!(status.battery_readings.len(), 4);
        let battery_requests = dev
            .transport
            .sent
            .borrow()
            .iter()
            .filter(|packet| packet.starts_with(&[2, 2]))
            .count();
        assert_eq!(battery_requests, 1);
    }

    #[test]
    fn test_firmware() {
        assert_eq!(mock_qc_ultra2().firmware().unwrap(), "8.2.20+g34cf029");
    }

    #[test]
    fn test_name() {
        assert_eq!(mock_qc_ultra2().name().unwrap(), "Fargo");
    }

    #[test]
    fn test_cnc() {
        let (cur, max) = mock_qc_ultra2().cnc().unwrap();
        assert_eq!(cur, 7);
        assert_eq!(max, 10);
    }

    #[test]
    fn test_eq() {
        let bands = mock_qc_ultra2().eq().unwrap();
        assert_eq!(bands.len(), 3);
        assert_eq!(bands[0].name, "Bass");
        assert_eq!(bands[0].current, 3);
        assert_eq!(bands[1].current, -2);
        assert_eq!(bands[2].current, -6);
    }

    #[test]
    fn test_multipoint() {
        assert!(mock_qc_ultra2().multipoint().unwrap());
    }

    #[test]
    fn test_sidetone() {
        assert_eq!(mock_qc_ultra2().sidetone().unwrap(), "medium");
    }

    #[test]
    fn test_auto_pause() {
        assert!(mock_qc_ultra2().auto_pause().unwrap());
    }

    #[test]
    fn test_mode() {
        assert_eq!(mock_qc_ultra2().mode().unwrap(), "quiet");
    }

    #[test]
    fn test_mode_idx() {
        assert_eq!(mock_qc_ultra2().mode_idx().unwrap(), 0);
    }

    #[test]
    fn test_buttons() {
        let btn = mock_qc_ultra2().buttons().unwrap();
        assert_eq!(btn.button_name, "Shortcut");
        assert_eq!(btn.event_name, "long_press");
        assert_eq!(btn.action_name, "Disabled");
    }

    #[test]
    fn test_status() {
        let s = mock_qc_ultra2().status().unwrap();
        assert_eq!(s.battery, 80);
        assert!(s.battery_readings.is_empty());
        assert_eq!(s.mode, "quiet");
        assert_eq!(s.cnc_level, 7);
        assert_eq!(s.cnc_max, 10);
        assert_eq!(s.name, "Fargo");
        assert_eq!(s.firmware, "8.2.20+g34cf029");
        assert_eq!(s.sidetone, "medium");
        assert!(s.multipoint);
        assert!(s.auto_pause);
    }

    #[test]
    fn test_config_access() {
        let dev = mock_qc_ultra2();
        assert_eq!(dev.config().info.name, "Bose QC Ultra Headphones 2");
        assert_eq!(dev.config().preset_modes.len(), 4);
    }

    #[test]
    fn test_unsupported_feature() {
        // QC35 has no EQ
        let t = MockTransport::new();
        let dev = BmapConnection::new(t, devices::qc35());
        assert!(dev.eq().is_err());
    }

    #[test]
    fn test_auth_error() {
        let mut t = MockTransport::new();
        t.add(1, 5, 0x04, &[5]); // ERROR: auth
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        match dev.cnc() {
            Err(BmapError::Auth(_)) => (),
            other => panic!("Expected Auth error, got {:?}", other),
        }
    }

    #[test]
    fn test_set_name_rejects_long_name() {
        let dev = BmapConnection::new(MockTransport::new(), devices::qc_ultra2());
        assert!(dev.set_name(&"x".repeat(32)).is_err());
    }

    #[test]
    fn test_device_error() {
        let mut t = MockTransport::new();
        t.add(1, 5, 0x04, &[8]); // ERROR: runtime
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        match dev.cnc() {
            Err(BmapError::Device { code, .. }) => assert_eq!(code, 8),
            other => panic!("Expected Device error, got {:?}", other),
        }
    }

    #[test]
    fn test_set_mode_accepts_processing_ack() {
        let mut t = MockTransport::new();
        t.add(31, 3, 0x07, &[]); // PROCESSING: async ack (prince)
        let dev = BmapConnection::new(t, devices::qc_prince());
        dev.set_mode("quiet", false).unwrap();
    }

    #[test]
    fn test_set_mode_rejects_unexpected_op() {
        let mut t = MockTransport::new();
        t.add(31, 3, 0x03, &[0]); // STATUS where RESULT/PROCESSING expected
        let dev = BmapConnection::new(t, devices::qc_prince());
        assert!(dev.set_mode("quiet", false).is_err());
    }

    #[test]
    fn test_status_tolerates_missing_features() {
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[50, 0xff, 0xff, 0x00]); // battery
        t.add(31, 3, 0x03, &[0x01]);                  // mode: aware
        // Everything else will error
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        let s = dev.status().unwrap();
        assert_eq!(s.battery, 50);
        assert_eq!(s.mode, "aware");
        assert!(s.eq.is_empty());
        assert_eq!(s.name, "");
    }

    #[test]
    fn test_has_feature() {
        let dev = mock_qc_ultra2();
        assert!(dev.has_feature("battery"));
        assert!(dev.has_feature("eq"));
        assert!(dev.has_feature("mode_config"));
        assert!(!dev.has_feature("nonexistent"));
    }

    #[test]
    fn test_has_feature_qc35() {
        let t = MockTransport::new();
        let dev = BmapConnection::new(t, devices::qc35());
        assert!(dev.has_feature("battery"));
        assert!(!dev.has_feature("eq"));
        assert!(dev.has_feature("sidetone"));  // QC35 has sidetone
        assert!(!dev.has_feature("mode_config"));
    }

    #[test]
    fn test_set_prompts() {
        let mut t = MockTransport::new();
        // GET returns current: enabled=true, lang=US English (0x21)
        t.add(1, 3, 0x03, &[0x21, 0, 0, 0x81, 2, 0, 0]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        // set_prompts reads current, then sends SETGET
        // Since our mock returns the same response for any op, this should succeed
        assert!(dev.set_prompts(false).is_ok());
    }

    #[test]
    fn test_set_eq() {
        let mut t = MockTransport::new();
        t.add(1, 7, 0x03, &[0xf6, 0x0a, 0x03, 0x00]); // EQ response
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(dev.set_eq(3, -2, 5).is_ok());
        // Verify 3 packets were sent (one per band)
        assert_eq!(dev.transport.sent.borrow().len(), 3);
    }

    #[test]
    fn test_set_sidetone() {
        let mut t = MockTransport::new();
        t.add(1, 11, 0x03, &[0x01, 0x02, 0x0f]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(dev.set_sidetone("low").is_ok());
    }

    #[test]
    fn test_set_sidetone_invalid() {
        let t = MockTransport::new();
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(dev.set_sidetone("loud").is_err());
    }

    #[test]
    fn test_set_mode_preset() {
        let mut t = MockTransport::new();
        t.add(31, 3, 0x06, &[0x01]); // RESULT for mode switch
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(dev.set_mode("aware", false).is_ok());
    }

    #[test]
    fn test_set_mode_unknown() {
        let t = MockTransport::new();
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        // "nonexistent" is not a preset, and modes() will fail (no mock for get_all_modes)
        assert!(dev.set_mode("nonexistent", false).is_err());
    }

    #[test]
    fn test_prince_set_wind_uses_mode_config_fallback() {
        let music = vec![
            0x03,0x00,0x0c,0x01,0x01,0x00,0x4d,0x75,0x73,0x69,0x63,0x00,0x00,0x00,0x00,0x00,
            0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
            0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x09,0x05,0x00,0x00,0x00,0x00,
        ];
        let mut t = MockTransport::new();
        t.add(31, 3, 0x03, &[3]); // current mode: Music
        let mut get_all = vec![31, 6, 0x03, music.len() as u8];
        get_all.extend_from_slice(&music);
        t.responses.insert((31, 1), get_all);
        t.add(31, 6, 0x03, &music);
        let dev = BmapConnection::new(t, devices::qc_prince());

        assert!(dev.set_wind(true).is_ok());

        let sent = dev.transport.sent.borrow();
        let last = sent.last().unwrap();
        assert_eq!(&last[..4], &[31, 6, 0x02, 39]);
        assert_eq!(last[4], 3);
        assert_eq!(last[4 + 35], 5);
        assert_eq!(last[4 + 38], 1);
    }

    #[test]
    fn test_prince_set_anc_rejects_missing_toggle() {
        let t = MockTransport::new();
        let dev = BmapConnection::new(t, devices::qc_prince());
        assert!(dev.set_anc(false).is_err());
    }

    // ── Free slot / profile lookup / address check (mirror Python) ─────

    fn mode(idx: u8, name: &str, editable: bool, configured: bool) -> ModeConfig {
        ModeConfig {
            mode_idx: idx, name: name.into(), cnc_level: 0, spatial: 0,
            wind_block: false, anc_toggle: false, editable, configured,
            prompt_b1: 0, prompt_b2: 0,
        }
    }

    /// A [31.6] STATUS frame in the 47-byte prince/QC45 ModeConfig layout.
    fn mode_frame(idx: u8, name: &str, editable: bool) -> Vec<u8> {
        let mut p = vec![0u8; 47];
        p[0] = idx;
        p[3] = editable as u8;
        p[4] = 1; // configured
        p[6..6 + name.len()].copy_from_slice(name.as_bytes());
        let mut f = vec![31, 6, 0x03, p.len() as u8];
        f.extend_from_slice(&p);
        f
    }

    fn qc45_with_modes(frames: &[Vec<u8>]) -> BmapConnection<MockTransport> {
        let mut t = MockTransport::new();
        t.responses.insert((31, 1), frames.concat());
        t.add(31, 6, 0x03, &[0]); // ModeConfig write ack
        BmapConnection::new(t, devices::qc45())
    }

    fn written_slots(dev: &BmapConnection<MockTransport>) -> Vec<u8> {
        dev.transport.sent.borrow().iter()
            .filter(|p| p[..3] == [31, 6, 0x02])
            .map(|p| p[4])
            .collect()
    }

    fn qc45() -> BmapConnection<MockTransport> {
        BmapConnection::new(MockTransport::new(), devices::qc45())
    }

    #[test]
    fn test_free_slot_cleared_slot_is_reusable() {
        // Firmware leaves 'configured' set after a slot is cleared.
        let modes = vec![
            mode(0, "Quiet", false, true), mode(1, "Aware", false, true),
            mode(2, "None", true, true), mode(3, "Gym", true, true),
        ];
        assert_eq!(qc45().find_free_slot(&modes).unwrap(), 2);
    }

    #[test]
    fn test_free_slot_blank_name_is_reusable() {
        let modes = vec![mode(2, " ", true, true), mode(3, "Gym", true, true)];
        assert_eq!(qc45().find_free_slot(&modes).unwrap(), 2);
    }

    #[test]
    fn test_free_slot_named_slots_are_not_free() {
        let modes = vec![mode(2, "Gym", true, true), mode(3, "Commute", true, true)];
        assert!(qc45().find_free_slot(&modes).is_err());
    }

    #[test]
    fn test_free_slot_missing_slot_is_free() {
        let modes = vec![mode(2, "Gym", true, true)];
        assert_eq!(qc45().find_free_slot(&modes).unwrap(), 3);
    }

    #[test]
    fn test_profile_delete_targets_custom_not_preset() {
        let dev = qc45_with_modes(&[
            mode_frame(1, "Aware", false), mode_frame(3, "Aware", true),
        ]);
        dev.delete_profile("aware").unwrap();
        assert_eq!(written_slots(&dev), vec![3]);
    }

    #[test]
    fn test_profile_preset_only_match_still_refused() {
        let dev = qc45_with_modes(&[mode_frame(1, "Aware", false)]);
        assert!(matches!(dev.delete_profile("Aware"),
            Err(BmapError::InvalidArg(m)) if m.contains("preset")));
        assert!(written_slots(&dev).is_empty());
    }

    #[test]
    fn test_profile_unknown_name_raises() {
        let dev = qc45_with_modes(&[mode_frame(3, "Gym", true)]);
        assert!(matches!(dev.delete_profile("Nope"),
            Err(BmapError::InvalidArg(m)) if m.contains("not found")));
    }

    #[test]
    fn test_create_profile_refuses_preset_name() {
        let dev = qc45_with_modes(&[mode_frame(3, "Gym", true)]);
        assert!(matches!(dev.create_profile(" AWARE", 0, 0, false, false),
            Err(BmapError::InvalidArg(m)) if m.contains("preset")));
        assert!(written_slots(&dev).is_empty());
    }

    #[test]
    fn test_create_profile_reuses_cleared_slot() {
        let dev = qc45_with_modes(&[
            mode_frame(2, "None", true), mode_frame(3, "Gym", true),
        ]);
        assert_eq!(dev.create_profile("Commute", 0, 0, false, false).unwrap(), 2);
        assert_eq!(written_slots(&dev), vec![2]);
    }

    #[test]
    fn test_address_mismatch_raises_desync() {
        // Ask for battery [2.2], answer with firmware [0.5].
        let mut t = MockTransport::new();
        let mut resp = vec![0, 5, 0x03, 3];
        resp.extend_from_slice(b"4.0");
        t.responses.insert((2, 2), resp);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.battery(),
            Err(BmapError::Desync(m)) if m.contains("[0.5], expected [2.2]")));
    }

    #[test]
    fn test_address_match_passes() {
        assert_eq!(mock_qc_ultra2().battery().unwrap(), 80);
    }

    #[test]
    fn test_set_eq_checks_address() {
        let mut t = MockTransport::new();
        t.responses.insert((1, 7), vec![2, 2, 0x03, 1, 42]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.set_eq(1, 2, 3), Err(BmapError::Desync(_))));
    }

    #[test]
    fn test_set_eq_surfaces_device_error() {
        let mut t = MockTransport::new();
        t.add(1, 7, 0x04, &[1]); // ERROR: length
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.set_eq(1, 2, 3), Err(BmapError::Device { code: 1, .. })));
        assert_eq!(dev.transport.sent.borrow().len(), 1);
    }

    #[test]
    fn test_set_mode_checks_address() {
        let mut t = MockTransport::new();
        t.responses.insert((31, 3), vec![2, 2, 0x06, 0]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.set_mode("aware", false), Err(BmapError::Desync(_))));
    }

    #[test]
    fn test_empty_reply_is_device_error_on_every_path() {
        let mut t = MockTransport::new();
        t.responses.insert((1, 10), vec![1, 10, 0x08, 0]); // unknown op
        t.responses.insert((31, 3), vec![31, 3, 0x06, 4, 1]); // truncated
        t.responses.insert((1, 7), vec![]); // nothing
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        let empty = |r: BmapResult<()>| matches!(r, Err(BmapError::Device { message, .. })
            if message == "Invalid or empty response");
        assert!(empty(dev.set_multipoint(true)));
        assert!(empty(dev.set_mode("aware", false)));
        assert!(empty(dev.set_eq(0, 0, 0)));
    }

    #[test]
    fn test_late_status_ahead_of_reply_is_skipped() {
        // prince sends STATUS [31.3] after acking START with PROCESSING.
        let mut t = MockTransport::new();
        t.responses.insert((2, 2), vec![31, 3, 0x03, 1, 0x01, 2, 2, 0x03, 4, 80, 0xff, 0xff, 0x00]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert_eq!(dev.battery().unwrap(), 80);
    }

    #[test]
    fn test_only_foreign_frames_is_desync() {
        let mut t = MockTransport::new();
        t.responses.insert((2, 2), vec![31, 3, 0x03, 1, 0x01, 0, 5, 0x03, 1, 0x34]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.battery(),
            Err(BmapError::Desync(m)) if m.contains("[31.3], expected [2.2]")));
    }

    #[test]
    fn test_setget_skips_stray_frame() {
        let mut t = MockTransport::new();
        t.responses.insert((1, 10), vec![31, 3, 0x03, 1, 0x01, 1, 10, 0x03, 1, 0x07]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        dev.set_multipoint(true).unwrap();
    }

    #[test]
    fn test_status_does_not_swallow_desync() {
        let mut t = MockTransport::new();
        t.add(2, 2, 0x03, &[80, 0xff, 0xff, 0x00]);
        t.add(31, 3, 0x03, &[0x00]);
        t.responses.insert((1, 7), vec![0, 5, 0x03, 1, 0x34]);
        let dev = BmapConnection::new(t, devices::qc_ultra2());
        assert!(matches!(dev.status(), Err(BmapError::Desync(_))));
    }
}
