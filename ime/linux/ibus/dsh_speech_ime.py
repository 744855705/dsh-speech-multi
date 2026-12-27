#!/usr/bin/env python3
"""IBus engine for the DSH speech IME (Phase 4 / GNOME).

The engine is only a thin front-end: it forwards the trigger key to the same Node helper over
the local socket and commits the text the helper sends back. It reads the socket on a worker
thread and marshals updates to the IBus main loop with GLib.idle_add.

The hotkey is not hardcoded here: hello/settings carry `linuxHotkeySpec`
(keysym + ctrl/alt/shift/meta) from the shared settings, exactly like the fcitx5 addon and
the Windows/macOS frontends.
"""
import json
import os
import socket
import subprocess
import threading
import time

import gi

gi.require_version("IBus", "1.0")
from gi.repository import GLib, IBus  # noqa: E402

# Reconnecting must never block the IBus main loop, so failures are retried from a
# GLib timeout with capped backoff instead of a blocking sleep loop.
MAX_RECONNECT_ATTEMPTS = 12
MAX_RECONNECT_DELAY_S = 5.0


def socket_path():
    override = os.environ.get("DSH_SPEECH_IME_SOCKET", "").strip()
    if override:
        return override
    runtime = os.environ.get("XDG_RUNTIME_DIR", "").strip()
    if runtime:
        return os.path.join(runtime, "dsh-speech-ime", "control.sock")
    return os.path.join("/tmp", "dsh-speech-ime-%d" % os.getuid(), "control.sock")


class DshSpeechEngine(IBus.Engine):
    def __init__(self, bus, object_path):
        super().__init__(bus, object_path)
        self._socket = None
        self._buffer = b""
        self._state = "idle"
        self._thread = None
        self._stop = threading.Event()
        self._hotkey_down = False
        # Parsed from hello/settings: {keysym, ctrl, alt, shift, meta} or None.
        self._hotkey_spec = None
        self._connect_attempts = 0
        self._spawned_helper = False
        self._reconnect_source = None
        self._connect_once()

    # ---- connection handling -------------------------------------------------

    def _connect_once(self):
        """Open the control socket once; never blocks the main loop for long."""
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.settimeout(0.5)
            sock.connect(socket_path())
            sock.settimeout(None)
        except OSError:
            self._schedule_reconnect()
            return
        self._socket = sock
        self._connect_attempts = 0
        sock.sendall(b'{"type":"hello"}' + b'\n')
        self._thread = threading.Thread(target=self._read_loop, args=(sock,), daemon=True)
        self._thread.start()

    def _schedule_reconnect(self):
        if self._reconnect_source is not None:
            return
        if self._connect_attempts >= MAX_RECONNECT_ATTEMPTS:
            return
        if not self._spawned_helper:
            self._spawned_helper = True
            self._spawn_helper()
        delay = min(MAX_RECONNECT_DELAY_S, 0.2 * (2 ** self._connect_attempts))
        self._connect_attempts += 1
        self._reconnect_source = GLib.timeout_add(int(delay * 1000), self._on_reconnect_timer)

    def _on_reconnect_timer(self):
        self._reconnect_source = None
        if self._socket is None and not self._stop.is_set():
            self._connect_once()
        return False

    def _spawn_helper(self):
        helper = os.environ.get("DSH_SPEECH_IME_HELPER", "dsh-speech-ime-helper")
        try:
            subprocess.Popen([helper, "serve"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        except OSError:
            pass

    def _send(self, payload):
        sock = self._socket
        if sock is None:
            return
        try:
            sock.sendall((json.dumps(payload) + "\n").encode("utf-8"))
        except OSError:
            self._socket = None
            GLib.idle_add(self._schedule_reconnect)

    # ---- helper protocol -----------------------------------------------------

    def _read_loop(self, sock):
        while not self._stop.is_set() and sock is not None:
            try:
                chunk = sock.recv(4096)
            except OSError:
                break
            if not chunk:
                break
            self._buffer += chunk
            while b"\n" in self._buffer:
                line, self._buffer = self._buffer.split(b"\n", 1)
                if not line.strip():
                    continue
                try:
                    message = json.loads(line.decode("utf-8"))
                except (ValueError, UnicodeDecodeError):
                    continue
                GLib.idle_add(self._handle_message, message)
        if self._socket is sock:
            self._socket = None
        GLib.idle_add(self._schedule_reconnect)

    def _handle_message(self, message):
        kind = message.get("type")
        if kind in ("hello", "settings"):
            settings = message.get("settings")
            if isinstance(settings, dict):
                spec = settings.get("linuxHotkeySpec")
                if isinstance(spec, dict) and isinstance(spec.get("keysym"), int):
                    self._hotkey_spec = spec
            return False
        if kind == "state":
            self._state = message.get("state", "idle")
            if self._state in ("recording", "transcribing", "preparing"):
                self.update_preedit_text(IBus.Text.new_from_string("语音输入: " + self._state), 0, True)
            else:
                self.hide_preedit_text()
        elif kind == "preview":
            self._state = "preview"
            self.update_preedit_text(IBus.Text.new_from_string(message.get("text", "")), 0, True)
        elif kind == "commit":
            self.commit_text(IBus.Text.new_from_string(message.get("text", "")))
            # A queued transcript can commit while the next utterance is still
            # recording or transcribing; keep that state until the next state event.
            if self._state not in ("recording", "transcribing"):
                self.hide_preedit_text()
                self._state = "idle"
        elif kind == "error":
            self.update_preedit_text(IBus.Text.new_from_string("语音输入: " + message.get("message", "失败")), 0, True)
        return False

    # ---- key handling --------------------------------------------------------

    def _hotkey_modifiers(self):
        """Modifier booleans of the configured chord, from linuxHotkeySpec."""
        spec = self._hotkey_spec or {}
        return (
            bool(spec.get("ctrl")),
            bool(spec.get("alt")),
            bool(spec.get("shift")),
            bool(spec.get("meta")),
        )

    def _matches_hotkey(self, keyval, state):
        spec = self._hotkey_spec
        if not spec or keyval != spec.get("keysym"):
            return False
        # IBus delivers key events with its own modifier vocabulary; GDK has no
        # RELEASE_MASK at all, so mixing the two raised AttributeError on every
        # hotkey press (L-08).
        modifiers = IBus.ModifierType
        ctrl = bool(state & modifiers.CONTROL_MASK)
        alt = bool(state & modifiers.MOD1_MASK)
        shift = bool(state & modifiers.SHIFT_MASK)
        meta = bool(state & modifiers.SUPER_MASK)
        return (ctrl, alt, shift, meta) == self._hotkey_modifiers()

    def _is_release(self, state):
        return bool(state & IBus.ModifierType.RELEASE_MASK)

    def process_key_event(self, keyval, keycode, state):
        modifiers = IBus.ModifierType
        release = self._is_release(state)

        # Release is matched on the keysym alone: the user usually lets go of Ctrl/Alt
        # before the main key, so requiring the modifiers to still be held left
        # _hotkey_down stuck and the next press was ignored.
        spec = self._hotkey_spec
        if release:
            if self._hotkey_down and spec is not None and keyval == spec.get("keysym"):
                self._hotkey_down = False
                self._send({"type": "trigger", "action": "release"})
                return True
            return False

        plain = not (state & (modifiers.CONTROL_MASK | modifiers.MOD1_MASK | modifiers.SUPER_MASK))
        if plain and keyval in (IBus.KEY_Return, IBus.KEY_KP_Enter, IBus.KEY_Escape):
            if self._state == "preview":
                self._send({"type": "trigger", "action": "confirm" if keyval != IBus.KEY_Escape else "cancel"})
                return True
            if self._state == "recording" and keyval == IBus.KEY_Escape:
                self._send({"type": "trigger", "action": "cancel"})
                return True
        if self._matches_hotkey(keyval, state):
            if not self._hotkey_down:
                self._hotkey_down = True
                self._send({"type": "trigger", "action": "press"})
            return True
        return False

    def focus_out(self):
        self._send({"type": "trigger", "action": "cancel"})
        self._state = "idle"
        self.hide_preedit_text()

    def reset(self):
        self._send({"type": "trigger", "action": "cancel"})
        self._state = "idle"
        self.hide_preedit_text()

    def destroy(self):
        self._stop.set()
        if self._socket is not None:
            try:
                self._socket.close()
            except OSError:
                pass
            self._socket = None


def main():
    bus = IBus.Bus()
    component = IBus.Component.new_from_file("/usr/share/ibus/component/dsh-speech-ime.xml")
    if component is not None:
        bus.register_component(component)
    factory = IBus.Factory.new(bus.get_connection())
    factory.add_engine("dsh-speech-ime", DshSpeechEngine)
    bus.request_name("org.freedesktop.IBus.DshSpeechIme")
    GLib.MainLoop().run()


if __name__ == "__main__":
    main()
