"""High-level BMAP device connection.

BmapConnection is the primary public API. It composes a transport with
a device configuration to provide typed read/write methods for all
supported features.

```python
import pybmap
with pybmap.connect() as dev:
    print(dev.battery())
    dev.set_cnc(8)
```
"""

from .constants import (
    OP_GET, OP_SETGET, OP_START, OP_STATUS, OP_RESULT, OP_ERROR,
    OP_PROCESSING, SIDETONE_NAMES, SIDETONE_VALUES, SPATIAL_VALUES,
    VOICE_LANGUAGES,
)
from .protocol import bmap_packet, parse_all_responses, fmt_response
from .errors import (
    BmapError, BmapAuthError, BmapDeviceError, BmapDesyncError,
    BmapInvalidArgError, BmapUnsupportedError,
)
from .types import AudioSettings, BatteryStatus, DeviceStatus
from .devices import parsers


# The device name field is 32 bytes on every BMAP device seen so far.
MAX_NAME_BYTES = 31

# The Bose app (validateProductName) allows at most 26 bytes of UTF-8 and only
# letters, digits, spaces and these four symbols.
BOSE_MUSIC_MAX_NAME_BYTES = 26
BOSE_MUSIC_NAME_SYMBOLS = "-'\u2018\u2019"


def _is_bose_music_name_char(char):
    """Whether the Bose app allows char in a name, from a subset of its rule.

    The Bose app allows any Unicode letter or digit. bosectl allows ASCII
    letters and digits and the Latin-1 and Latin Extended-A letters
    (U+00C0-U+017F without the signs \u00d7 and \u00f7), the same in all three
    languages, so it never sends a name the Bose app would refuse.
    """
    code = ord(char)
    return (code < 128 and char.isalnum()) or char == " " \
        or char in BOSE_MUSIC_NAME_SYMBOLS \
        or (0xC0 <= code <= 0x17F and code not in (0xD7, 0xF7))


def check_bose_music_name(name):
    """Raise BmapInvalidArgError unless the Bose app would accept name."""
    if not name.strip(" "):
        raise BmapInvalidArgError("Name must not be empty")
    if not all(_is_bose_music_name_char(c) for c in name):
        raise BmapInvalidArgError(
            "Name may only have letters, digits, spaces and - ' \u2018 \u2019")
    if len(name.encode("utf-8")) > BOSE_MUSIC_MAX_NAME_BYTES:
        raise BmapInvalidArgError(
            "Name must be at most %d bytes of UTF-8" % BOSE_MUSIC_MAX_NAME_BYTES)


class BmapConnection:
    """High-level connection to a BMAP device.

    All feature methods look up addresses and parsers from the device
    config, so the same connection class works for any supported device.
    Methods for unsupported features raise BmapError.
    """

    def __init__(self, transport, device):
        """
        Args:
            transport: A connected RfcommTransport instance.
            device: A device config module (e.g., pybmap.devices.qc_ultra2).
        """
        self._transport = transport
        self._device = device

    def _feature(self, name):
        """Look up a feature config entry. Raises BmapError if unsupported."""
        features = self._device.FEATURES
        if name not in features:
            raise BmapUnsupportedError(
                "%s does not support '%s'" % (
                    self._device.DEVICE_INFO.get("name", "Device"), name
                )
            )
        return features[name]

    def _writable_feature(self, name):
        """Look up a feature to write. Raises BmapError if it is read-only.

        A device config marks a feature read-only when the device answers
        reads of it but no write to it has been checked on the hardware.
        """
        feat = self._feature(name)
        if feat.get("read_only"):
            raise BmapUnsupportedError(
                "%s can read '%s' but bosectl does not write it yet: no write "
                "has been checked on this device" % (
                    self._device.DEVICE_INFO.get("name", "Device"), name))
        return feat

    def _select_reply(self, data, fblock, func):
        """Pick the frame answering [fblock.func] out of a received buffer.

        The buffer can hold more than the reply: an unsolicited STATUS, or a
        late frame such as the STATUS prince sends after acking START [31.3]
        with PROCESSING. Those are skipped. If frames arrived but none came
        from the requested address, the socket is out of step with the
        requests: after a reconnect it can still hold answers queued before
        the drop, and every read returns the previous request's answer.
        Parsing that as the right reply would surface plausible-looking wrong
        data, so raise instead.

        Returns None when the buffer holds no valid frame at all.
        """
        frames = parse_all_responses(data)
        for frame in frames:
            if (frame.fblock, frame.func) == (fblock, func):
                return frame
        if frames:
            raise BmapDesyncError(
                "Response came from [%d.%d], expected [%d.%d]. "
                "Reopen the connection."
                % (frames[0].fblock, frames[0].func, fblock, func)
            )
        return None

    def _check_reply(self, data, fblock, func):
        """Validate a single reply: present, from the right address, not ERROR.

        Every single-reply path (GET, SETGET, START) goes through here so a
        truncated frame, a desynced socket or a device error surface the same
        way in all of them.
        """
        parsed = self._select_reply(data, fblock, func)
        if parsed is None:
            raise BmapDeviceError("Invalid or empty response")
        if parsed.op == OP_ERROR:
            self._raise_error(parsed)
        return parsed

    def _get_payload(self, feature_name):
        """Send a GET request and return its raw payload."""
        feat = self._feature(feature_name)
        fblock, func = feat["addr"]
        resp = self._transport.send_recv(bmap_packet(fblock, func, OP_GET))
        return self._check_reply(resp, fblock, func).payload

    def _get(self, feature_name):
        """Send a GET request and return its parsed payload."""
        feat = self._feature(feature_name)
        payload = self._get_payload(feature_name)
        parser = feat.get("parser")
        if parser:
            return parser(payload)
        return payload

    def _setget(self, feature_name, payload):
        """Send a SETGET request and return the parsed response."""
        feat = self._writable_feature(feature_name)
        fblock, func = feat["addr"]
        resp = self._transport.send_recv(
            bmap_packet(fblock, func, OP_SETGET, payload)
        )
        return self._check_reply(resp, fblock, func)

    def _start(self, feature_name, payload=b""):
        """Send a START request and return the parsed response."""
        feat = self._feature(feature_name)
        fblock, func = feat["addr"]
        resp = self._transport.send_recv(
            bmap_packet(fblock, func, OP_START, payload)
        )
        return self._check_reply(resp, fblock, func)

    def _start_drain(self, feature_name, payload=b""):
        """Send a START request and drain all responses."""
        feat = self._feature(feature_name)
        fblock, func = feat["addr"]
        data = self._transport.send_recv(
            bmap_packet(fblock, func, OP_START, payload), drain=True
        )
        return parse_all_responses(data)

    def _safe_read(self, method, default):
        """Call a read method, returning default on BmapError.

        A desync is re-raised: every later read on the same socket would be
        wrong too, so a status snapshot built from defaults would hide it.
        """
        try:
            return method()
        except BmapDesyncError:
            raise
        except BmapError:
            return default

    def _raise_error(self, parsed):
        """Raise the appropriate exception for an ERROR response."""
        from .constants import ERROR_NAMES
        if parsed.payload:
            code = parsed.payload[0]
            name = ERROR_NAMES.get(code, "error %d" % code)
            if code == 5:
                raise BmapAuthError("Authentication required: %s" % fmt_response(parsed))
            raise BmapDeviceError(
                "%s: %s" % (name, fmt_response(parsed)),
                error_code=code,
            )
        raise BmapDeviceError(fmt_response(parsed))

    # ── Read Operations ──────────────────────────────────────────────────────

    def battery(self):
        """Battery percentage (int)."""
        return self.battery_status().aggregate

    def battery_status(self):
        """Aggregate and component levels from one battery response."""
        feature = self._feature("battery")
        payload = self._get_payload("battery")

        aggregate_id = self.battery_aggregate_id
        if aggregate_id is None:
            parser = feature.get("parser", parsers.parse_battery)
            aggregate = parser(payload)
            if aggregate is None:
                raise BmapDeviceError("Empty battery response")
            return BatteryStatus(aggregate=aggregate, readings=[])

        try:
            readings = parsers.parse_battery_readings(payload)
        except ValueError as error:
            raise BmapDeviceError(str(error)) from error
        aggregate = next(
            (reading.level for reading in readings
             if reading.component_id == aggregate_id),
            None,
        )
        if aggregate is None:
            # Aggregate missing or 0xFF: fall back to the lowest bud reading.
            sources = self.battery_aggregate_sources
            aggregate = min(
                (reading.level for reading in readings
                 if reading.component_id in sources),
                default=None,
            )
        if aggregate is None:
            raise BmapDeviceError(
                "Battery response missing aggregate component %d" % aggregate_id)
        return BatteryStatus(aggregate=aggregate, readings=readings)

    def battery_readings(self):
        """Component battery readings, when the device reports multiple cells."""
        return self.battery_status().readings

    def firmware(self):
        """Firmware version string."""
        return self._get("firmware")

    def name(self):
        """Device Bluetooth name."""
        return self._get("product_name")

    def mode(self):
        """Current audio mode name (str).

        Returns preset name for known indices, or custom profile name.
        """
        idx = self.mode_idx()
        if idx is None:
            return None
        return self._mode_name_from_idx(idx)

    def mode_idx(self):
        """Current audio mode index (int)."""
        feat = self._feature("current_mode")
        fblock, func = feat["addr"]
        resp = self._transport.send_recv(bmap_packet(fblock, func, OP_GET))
        parsed = self._select_reply(resp, fblock, func)
        if parsed and parsed.payload:
            return parsed.payload[0]
        return None

    def _mode_name_from_idx(self, idx):
        """Resolve a mode index to a name without an extra GET."""
        by_idx = self._device.MODE_BY_IDX
        if idx in by_idx:
            return by_idx[idx]
        # Custom profile — need to fetch modes (one drain, not a GET)
        try:
            modes = self.modes()
            if idx in modes:
                return modes[idx].name
        except BmapError:
            pass
        return "unknown(%d)" % idx

    def cnc(self):
        """Noise cancellation (current, max) tuple."""
        return self._get("cnc")

    def eq(self):
        """EQ bands (list of EqBand)."""
        return self._get("eq")

    def sidetone(self):
        """Sidetone level name (str)."""
        raw = self._get("sidetone")
        return SIDETONE_NAMES.get(raw, "unknown(%s)" % raw)

    def multipoint(self):
        """Multipoint enabled (bool)."""
        return self._get("multipoint")

    def auto_pause(self):
        """Auto play/pause enabled (bool)."""
        return self._get("auto_pause")

    def auto_answer(self):
        """Auto-answer calls enabled (bool)."""
        return self._get("auto_answer")

    def source(self):
        """Active audio source. Returns AudioSource namedtuple.

        Queries AudioManagement [5.1] for the current source type
        (none, bluetooth, auxiliary) and associated data.
        """
        return self._get("source")

    def anr(self):
        """Active Noise Reduction mode (str: off/high/wind/low).

        Used by QC35 instead of CNC. Returns the current ANR level name.
        """
        return self._get("anr")

    def audio_settings(self):
        """Current audio settings as AudioSettings.

        Newer devices expose this directly at [31.10]. Devices such as
        QuietComfort Headphones/prince expose the same live CNC/wind fields
        through the current editable ModeConfig instead.
        """
        if self.has_feature("audio_settings"):
            return self._get("audio_settings")

        if self._anc_in_cnc():
            step, enabled = self._cnc_step_and_flag()
            return AudioSettings(cnc_level=step, auto_cnc=0, spatial=0,
                                 wind_block=0, anc_toggle=enabled)

        config = self._current_mode_config()
        return AudioSettings(
            cnc_level=config.cnc_level,
            auto_cnc=config.auto_cnc,
            spatial=config.spatial,
            wind_block=config.wind_block,
            anc_toggle=config.anc_toggle,
        )

    def cnc_presets(self):
        """The three CNC steps the headphones' button cycles through.

        NC 700 [1.15]: [selected index, step, step, step]. Steps use the CNC
        scale (0 = most cancelling).
        """
        payload = self._get_payload("cnc_presets")
        if len(payload) < 4:
            raise BmapDeviceError("Invalid or empty response")
        return list(payload[1:4])

    def cnc_persist(self):
        """Whether the headphones remember the last CNC level (NC 700 [1.14])."""
        return self._get("cnc_persist")

    def prompts(self):
        """Voice prompts (enabled, language_name) tuple."""
        enabled, lang_id = self._get("voice_prompts")
        return (enabled, VOICE_LANGUAGES.get(lang_id, "lang%d" % lang_id))

    def buttons(self):
        """Button mapping (ButtonMapping namedtuple)."""
        return self._get("buttons")

    def modes(self):
        """All mode configurations. Returns dict of idx -> ModeConfig."""
        responses = self._start_drain("get_all_modes")
        mode_config_addr = self._feature("mode_config")["addr"]
        parser = self._feature("mode_config").get("parser")
        modes = {}
        for resp in responses:
            if (resp.fblock == mode_config_addr[0] and
                    resp.func == mode_config_addr[1] and
                    resp.op == OP_STATUS and resp.payload and
                    len(resp.payload) >= 6):
                config = parser(resp.payload) if parser else resp.payload
                if config is not None:
                    modes[config.mode_idx] = config
        return modes

    def status(self):
        """Full device status snapshot. Returns DeviceStatus namedtuple."""
        # Single GET for mode index, derive name without extra round trip.
        current_idx = self._safe_read(self.mode_idx, None)
        current_name = self._mode_name_from_idx(current_idx) if current_idx is not None else ""
        cnc_cur, cnc_max = self._safe_read(self.cnc, (0, 10))
        prompts_on, prompts_lang = self._safe_read(self.prompts, (False, ""))
        battery = self.battery_status()

        return DeviceStatus(
            battery=battery.aggregate,
            battery_readings=battery.readings,
            mode=current_name,
            mode_idx=current_idx,
            cnc_level=cnc_cur, cnc_max=cnc_max,
            eq=self._safe_read(self.eq, []),
            name=self._safe_read(self.name, ""),
            firmware=self._safe_read(self.firmware, ""),
            sidetone=self._safe_read(self.sidetone, "off"),
            multipoint=self._safe_read(self.multipoint, False),
            auto_pause=self._safe_read(self.auto_pause, False),
            auto_answer=self._safe_read(self.auto_answer, False),
            prompts_enabled=prompts_on, prompts_language=prompts_lang,
        )

    # ── Write Operations ─────────────────────────────────────────────────────

    def set_mode(self, name, announce=False):
        """Switch to a mode by name (preset or custom profile).

        Args:
            name: Mode name (e.g. "quiet", "aware", or a custom profile name).
            announce: If True, play voice prompt when switching.
        """
        preset = self._device.PRESET_MODES
        name_lower = name.lower()
        if name_lower in preset:
            idx = preset[name_lower]["idx"]
        else:
            modes = self.modes()
            found = None
            for mode_idx, config in modes.items():
                if config.name.lower() == name_lower:
                    found = mode_idx
                    break
            if found is None:
                raise BmapError("Unknown mode: %s" % name)
            idx = found

        resp = self._start("current_mode", bytes([idx, 1 if announce else 0]))
        # Some firmware (QC Headphones "prince") acks START [31.3] with
        # PROCESSING and applies the switch asynchronously.
        if resp.op not in (OP_RESULT, OP_PROCESSING):
            raise BmapDeviceError("Mode switch failed: %s" % fmt_response(resp))

    def set_cnc(self, level):
        """Set noise cancellation level (0-10).

        Scale is inverted: 0 = maximum ANC (blocks most outside sounds),
        10 = most ambient pass-through. The effect is only audible when
        anc_toggle=on AND wind_block=off — wind block masks CNC changes.

        Uses direct [1.5] SETGET on devices without AudioSettingsConfig
        (QC Earbuds), or [31.10] AudioSettingsConfig on newer devices. On a
        device whose ANC on/off is the [1.5] enabled bit (NC 700), ANC stays
        as it was.
        """
        if not 0 <= level <= 10:
            raise ValueError("CNC level must be 0-10, got %d" % level)
        if self._anc_in_cnc():
            _, enabled = self._cnc_step_and_flag()
            self._cnc_write_with_anc_on(level, enabled)
            return
        # QC Earbuds (and similar): use direct [1.5] CNC SETGET when available
        feat = self._feature("cnc")
        if feat.get("builder") and not self.has_feature("audio_settings"):
            self._setget("cnc", feat["builder"](level))
        else:
            self._update_audio_settings(cnc_level=level)

    def set_anc(self, enabled):
        """Toggle Active Noise Cancellation on/off (bool)."""
        if self._anc_in_cnc():
            step, was_on = self._cnc_step_and_flag()
            if not enabled:
                self._setget("cnc", bytes([step, 0]))
                return
            # Switching ANC on ignores the step and recalls the selected
            # preset, so the step is written again once ANC is on.
            if not was_on:
                self._setget("cnc", bytes([step, 1]))
            self._setget("cnc", bytes([step, 1]))
            return
        self._update_audio_settings(anc_toggle=bool(enabled))

    def _anc_in_cnc(self):
        """Whether ANC on/off is bit 0 of CNC [1.5]'s flags byte (ANC_IN_CNC).

        [1.5] is then [steps, step, flags] (NC 700).
        """
        return bool(getattr(self._device, "ANC_IN_CNC", False))

    def _cnc_step_and_flag(self):
        """Current CNC step and ANC enabled (flags bit 0) from CNC [1.5]."""
        payload = self._get_payload("cnc")
        if len(payload) < 3:
            raise BmapDeviceError("Invalid or empty response")
        return payload[1], bool(payload[2] & 0x01)

    def _cnc_write_with_anc_on(self, step, enabled, write=None):
        """Run write (if any) with ANC on, then leave CNC at step, ANC as enabled.

        A [1.5] write that switches ANC on or off ignores its step: switching
        on recalls the selected preset, switching off keeps the step. So with
        ANC off, ANC is switched on first, the step is written while ANC is on,
        and ANC is switched off again, also when write fails. Then the error
        raised is write's, not one from restoring CNC.
        """
        error = None

        def attempt(operation, *args):
            nonlocal error
            try:
                operation(*args)
            except BaseException as exc:  # Also restore ANC on Ctrl-C.
                if error is None:
                    error = exc

        on = bytes([step, 1])
        if not enabled:
            attempt(self._setget, "cnc", on)
        if error is None:
            if write is not None:
                attempt(write)
            attempt(self._setget, "cnc", on)
        if not enabled:
            attempt(self._setget, "cnc", bytes([step, 0]))
        if error is not None:
            raise error

    def set_wind(self, enabled):
        """Toggle Wind Block on/off (bool)."""
        self._update_audio_settings(wind_block=bool(enabled))

    def set_anr(self, level):
        """Set Active Noise Reduction mode (off/high/wind/low).

        Used by QC35 instead of set_cnc().
        """
        feat = self._feature("anr")
        builder = feat.get("builder")
        self._setget("anr", builder(level))

    def set_eq(self, bass=0, mid=0, treble=0):
        """Set 3-band equalizer (-10 to +10 each)."""
        feat = self._writable_feature("eq")
        builder = feat.get("builder")
        levels = (bass, mid, treble)
        if any(not -10 <= val <= 10 for val in levels):
            raise ValueError("EQ value must be -10 to +10")
        for band_id, val in enumerate(levels):
            payload = builder(val, band_id) if builder else bytes([val & 0xFF, band_id])
            self._setget("eq", payload)

    def set_cnc_presets(self, first, second, third):
        """Set the three CNC steps the button cycles through (0-10 each).

        Writing [1.15] makes the headphones switch to the selected preset, so
        the selected index is the preset equal to the current CNC step (else
        the first), and [1.5] is then written back to keep CNC as it was.
        The NC 700 refuses a [1.15] write while ANC is off (ERROR InvalidData),
        so the write runs with ANC on (see _cnc_write_with_anc_on).
        """
        steps = [first, second, third]
        for step in steps:
            if not 0 <= step <= 10:
                raise ValueError("CNC preset must be 0-10, got %d" % step)
        self._writable_feature("cnc_presets")
        step, enabled = self._cnc_step_and_flag()
        selected = steps.index(step) if step in steps else 0
        self._cnc_write_with_anc_on(step, enabled, lambda: self._setget(
            "cnc_presets", bytes([selected] + steps)))

    def set_cnc_persist(self, enabled):
        """Set whether the headphones remember the last CNC level (bool)."""
        builder = self._writable_feature("cnc_persist")["builder"]
        self._setget("cnc_persist", builder(enabled))

    def set_spatial(self, mode):
        """Set spatial audio mode ("off", "room", or "head")."""
        if mode not in SPATIAL_VALUES:
            raise ValueError("Spatial mode must be off, room, or head")
        self._update_audio_settings(spatial=SPATIAL_VALUES[mode])

    def _update_audio_settings(self, **overrides):
        """Read current audio settings and write back with overrides.

        Uses AudioModesSettingsConfig [31.10] SETGET — the same register
        the Bose app writes to. Unauthenticated on QC Ultra 2+.
        """
        if not self.has_feature("audio_settings"):
            return self._update_current_mode_config(**overrides)
        settings = self._get("audio_settings")
        feat = self._feature("audio_settings")
        builder = feat["builder"]
        self._setget("audio_settings", builder(
            cnc_level=overrides.get("cnc_level", settings.cnc_level),
            spatial=overrides.get("spatial", settings.spatial),
            wind_block=overrides.get("wind_block", settings.wind_block),
            anc_toggle=overrides.get("anc_toggle", settings.anc_toggle),
        ))

    def _update_current_mode_config(self, **overrides):
        """Fallback live audio update through the current ModeConfig."""
        if not self.has_feature("mode_config"):
            raise BmapUnsupportedError("Device does not support direct audio settings")

        if ("anc_toggle" in overrides and
                not getattr(self._device, "SUPPORTS_ANC_TOGGLE", True)):
            raise BmapUnsupportedError("Device does not expose an ANC on/off toggle")

        config = self._current_mode_config()
        if not config.editable:
            raise BmapUnsupportedError(
                "Current mode '%s' is not editable on this device" % config.name
            )
        self._write_mode_from_config(config.mode_idx, config, **overrides)

    def set_name(self, new_name):
        """Set device Bluetooth name (UTF-8, at most MAX_NAME_BYTES bytes).

        A device with BOSE_MUSIC_NAMES takes only names the Bose app accepts
        (check_bose_music_name).
        """
        if getattr(self._device, "BOSE_MUSIC_NAMES", False):
            check_bose_music_name(new_name)
        data = new_name.encode("utf-8")
        if len(data) > MAX_NAME_BYTES:
            raise ValueError(
                "Name must be at most %d bytes of UTF-8" % MAX_NAME_BYTES)
        self._setget("product_name", data)

    def set_sidetone(self, level):
        """Set sidetone level ("off", "low", "medium", or "high")."""
        level_lower = level.lower()
        if level_lower not in SIDETONE_VALUES:
            raise ValueError("Sidetone must be off, low, medium, or high")
        feat = self._writable_feature("sidetone")
        builder = feat.get("builder")
        payload = builder(SIDETONE_VALUES[level_lower])
        self._setget("sidetone", payload)

    def set_multipoint(self, enabled):
        """Toggle multipoint connection (bool)."""
        feat = self._writable_feature("multipoint")
        builder = feat.get("builder")
        self._setget("multipoint", builder(enabled))

    def set_auto_pause(self, enabled):
        """Toggle auto play/pause on ear removal (bool)."""
        feat = self._feature("auto_pause")
        builder = feat.get("builder")
        self._setget("auto_pause", builder(enabled))

    def set_auto_answer(self, enabled):
        """Toggle auto-answer calls (bool)."""
        feat = self._feature("auto_answer")
        builder = feat.get("builder")
        self._setget("auto_answer", builder(enabled))

    def set_prompts(self, enabled):
        """Toggle voice prompts. Preserves current language setting."""
        current_enabled, lang_name = self.prompts()
        # Recover language ID from name
        lang_id = 0
        for lid, lname in VOICE_LANGUAGES.items():
            if lname == lang_name:
                lang_id = lid
                break
        feat = self._feature("voice_prompts")
        builder = feat.get("builder")
        self._setget("voice_prompts", builder(enabled, lang_id))

    def power_off(self):
        """Power off the device."""
        self._start("power", bytes([0x00]))

    def set_buttons(self, button_id, event, action):
        """Remap a button action via SETGET [1.9].

        Args:
            button_id: Button ID (int or name like "Action", "Shortcut").
            event: Event type (int or name like "single_press", "long_press").
            action: Action mode (int or name like "VPA", "ANC", "Disabled").
        """
        feat = self._feature("buttons")
        builder = feat.get("builder")
        if not builder:
            raise BmapUnsupportedError("Button remapping not supported on this device")
        payload = builder(button_id, event, action)
        resp = self._setget("buttons", payload)
        parser = feat.get("parser")
        if parser and resp.payload:
            return parser(resp.payload)
        return resp

    def route(self, mac):
        """Switch active audio to a paired BT device by MAC address.

        Uses DeviceManagement ROUTING [4.12] START to route audio UP
        to the specified device.

        Args:
            mac: Target device MAC as "XX:XX:XX:XX:XX:XX".
        """
        feat = self._feature("routing")
        builder = feat.get("builder")
        payload = builder(mac)
        self._start("routing", payload)

    def pair(self):
        """Enter Bluetooth pairing mode."""
        self._start("pairing", bytes([0x01]))

    # ── Profile Management ───────────────────────────────────────────────────

    def create_profile(self, name, cnc_level=0, spatial=0,
                       wind_block=1, anc_toggle=1):
        """Create a custom profile in the first available slot.

        Returns the slot index used.
        """
        modes = self.modes()
        self._refuse_preset_name(name, modes)
        slot = self._find_free_slot(modes)
        if slot is None:
            raise BmapError("No free profile slot available")
        self._write_mode(slot, name, cnc_level=cnc_level, spatial=spatial,
                         wind_block=wind_block, anc_toggle=anc_toggle)
        return slot

    def update_profile(self, name, rename=None, **settings):
        """Update an existing custom profile by name.

        Args:
            name: Current profile name (case-insensitive).
            rename: Optional new name for the profile.
            **settings: cnc_level, spatial, wind_block, anc_toggle overrides.
        """
        if rename is not None:
            settings["name"] = rename
        found = self._find_profile(name)
        if found is None:
            raise BmapError("Profile '%s' not found" % name)
        idx, config = found
        if not config.editable:
            raise BmapError("Cannot modify preset mode '%s'" % name)
        new_name = settings.get("name")
        if new_name is not None and new_name.strip().lower() != config.name.strip().lower():
            self._refuse_preset_name(new_name, self.modes())
        self._write_mode_from_config(idx, config, **settings)

    def _refuse_preset_name(self, name, modes):
        """Refuse a custom profile name that matches a preset (any case).

        Mode switching resolves preset names first, so a custom profile named
        like a preset can never be selected by name.
        """
        wanted = name.strip().lower()
        presets = {n.lower() for n in getattr(self._device, "PRESET_MODES", {})}
        presets |= {cfg.name.strip().lower() for cfg in modes.values()
                    if not cfg.editable}
        if wanted in presets:
            raise BmapInvalidArgError(
                "'%s' is a preset mode name; choose a different profile name"
                % name
            )

    def _find_profile(self, name):
        """Look up a profile by name, preferring editable slots.

        A custom profile may carry the same name as a preset. Returning the
        preset first makes that custom profile impossible to edit or delete.
        """
        modes = self.modes()
        matches = [(idx, cfg) for idx, cfg in sorted(modes.items())
                   if cfg.name.lower() == name.lower()]
        for idx, cfg in matches:
            if cfg.editable:
                return (idx, cfg)
        return matches[0] if matches else None

    def delete_profile(self, name):
        """Delete a custom profile by resetting its slot."""
        found = self._find_profile(name)
        if found is None:
            raise BmapError("Profile '%s' not found" % name)
        idx, config = found
        if not config.editable:
            raise BmapError("Cannot delete preset mode '%s'" % name)
        self._write_mode(idx, "None", cnc_level=0, spatial=0,
                         wind_block=0, anc_toggle=0)

    def profiles(self):
        """List all mode profiles (presets + custom). Returns list of ModeConfig."""
        return list(self.modes().values())

    # ── Low-Level ────────────────────────────────────────────────────────────

    def send_raw(self, hex_str):
        """Send raw hex bytes as a BMAP packet. Returns list of BmapResponse."""
        data = bytes.fromhex(hex_str.replace(" ", ""))
        resp = self._transport.send_recv(data, drain=True)
        return parse_all_responses(resp)

    @property
    def device_info(self):
        """Device identification dict."""
        return self._device.DEVICE_INFO

    @property
    def battery_components(self):
        """Known component ID to label mappings for battery readings."""
        return getattr(self._device, "BATTERY_COMPONENTS", {})

    @property
    def battery_aggregate_id(self):
        """Component ID used for the generic battery level, when applicable."""
        return getattr(self._device, "BATTERY_AGGREGATE_ID", None)

    @property
    def battery_aggregate_sources(self):
        """Component IDs whose lowest level stands in for a missing aggregate."""
        return getattr(self._device, "BATTERY_AGGREGATE_SOURCES", ())

    @property
    def preset_modes(self):
        """Preset mode definitions dict (name -> {idx, description})."""
        return self._device.PRESET_MODES

    @property
    def status_supported_only(self):
        """Whether `status` should show only settings the device has."""
        return getattr(self._device, "STATUS_SUPPORTED_ONLY", False)

    def has_feature(self, name):
        """Check if the connected device supports a feature."""
        return name in self._device.FEATURES

    # ── Internal Helpers ─────────────────────────────────────────────────────

    def _ensure_editable_profile(self):
        """Ensure we're on an editable profile. Returns (slot_idx, ModeConfig).

        If on a preset, finds/creates a "Custom" profile and returns that.
        """
        modes = self.modes()
        current_idx = self.mode_idx()

        if current_idx in modes:
            config = modes[current_idx]
            if config.editable:
                return current_idx, config

        # On a preset — need a custom slot
        for idx, config in sorted(modes.items()):
            if config.name.lower() == "custom" and config.editable:
                return idx, config

        slot = self._find_free_slot(modes)
        if slot is None:
            raise BmapError("No free profile slot available")

        # Read current CNC to carry over
        cnc_cur = 0
        try:
            cnc_cur, _ = self.cnc()
        except BmapError:
            pass

        # Write a new "Custom" profile
        self._write_mode(slot, "Custom", cnc_level=cnc_cur)
        # Re-read to get the full config
        modes = self.modes()
        return slot, modes.get(slot)

    def _current_mode_config(self):
        """Return ModeConfig for the current mode index."""
        idx = self.mode_idx()
        modes = self.modes()
        if idx not in modes:
            raise BmapError("Current mode config not available")
        return modes[idx]

    def _find_free_slot(self, modes):
        """Find the first free editable slot.

        A slot is free when its name is the "None" sentinel or blank. The
        'configured' bit is not part of the test: firmware sets it on first
        write and never clears it, so a deleted slot keeps it and would
        otherwise stay unusable. Same rule as find_free_slot() in the Rust
        and C++ libraries.
        """
        for idx in self._device.EDITABLE_SLOTS:
            if idx not in modes:
                return idx
            if modes[idx].name.strip().lower() in ("none", ""):
                return idx
        return None

    def _write_mode(self, slot, name, cnc_level=0, spatial=0,
                    wind_block=1, anc_toggle=1, prompt_b1=0, prompt_b2=0):
        """Write a mode config to a slot via ModeConfig SETGET."""
        feat = self._feature("mode_config")
        builder = feat.get("builder")
        if not builder:
            raise BmapUnsupportedError("Device does not support mode configuration")
        payload = builder(
            mode_idx=slot, name=name, cnc_level=cnc_level,
            spatial=spatial, wind_block=wind_block, anc_toggle=anc_toggle,
            prompt_b1=prompt_b1, prompt_b2=prompt_b2,
        )
        fblock, func = feat["addr"]
        resp = self._transport.send_recv(
            bmap_packet(fblock, func, OP_SETGET, payload), drain=True
        )
        responses = parse_all_responses(resp)
        if not any(r.op == OP_STATUS for r in responses):
            raise BmapDeviceError("Mode config write failed")

    def _write_mode_from_config(self, slot, config, **overrides):
        """Write a mode config preserving existing values, with overrides."""
        if config is None:
            self._write_mode(slot, "Custom", **overrides)
            return

        kw = {
            "name": overrides.get("name", config.name),
            "cnc_level": overrides.get("cnc_level", config.cnc_level),
            "spatial": overrides.get("spatial", config.spatial),
            "wind_block": overrides.get("wind_block", config.wind_block),
            "anc_toggle": overrides.get("anc_toggle", config.anc_toggle),
            "prompt_b1": config.prompt_bytes[0],
            "prompt_b2": config.prompt_bytes[1],
        }
        self._write_mode(slot, **kw)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self._transport.close()

    def close(self):
        """Close the connection."""
        self._transport.close()
