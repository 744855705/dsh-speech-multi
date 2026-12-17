#!/usr/bin/env python3
"""IBus engine for the DSH speech IME (Phase 4 / GNOME).

The engine is only a thin front-end: it forwards the trigger key to the same Node helper over
the local socket and commits the text the helper sends back. It reads the socket on a worker
thread and marshals updates to the IBus main loop with GLib.idle_add.
"""
import json
import os
import socket
import subprocess
import sys
import threading
import time

import gi

gi.require_version("IBus", "1.0")
from gi.repository import GLib, IBus  # noqa: E402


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
        self._connect()

    def _connect(self):
        for attempt in range(30):
            try:
                sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                sock.connect(socket_path())
                self._socket = sock
                sock.sendall(b'{"type":"hello"}\n')
                self._thread = threading.Thread(target=self._read_loop, daemon=True)
                self._thread.start()
                return
            except OSError:
                if attempt == 0:
                    self._spawn_helper()
                time.sleep(0.2)

    def _spawn_helper(self):
        helper = os.environ.get("DSH_SPEECH_IME_HELPER", "dsh-speech-ime-helper")
        try:
            subprocess.Popen([helper, "serve"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        except OSError:
            pass

    def _send(self, payload):
        sock = self._socket
        if sock is None:
            self._connect()
            sock = self._socket
        if sock is None:
            return
        try:
            sock.sendall((json.dumps(payload) + "\n").encode("utf-8"))
        except OSError:
            self._socket = None

    def _read_loop(self):
        sock = self._socket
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
        self._socket = None

    def _handle_message(self, message):
        kind = message.get("type")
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
            self.hide_preedit_text()
            self._state = "idle"
        elif kind == "error":
            self.update_preedit_text(IBus.Text.new_from_string("语音输入: " + message.get("message", "失败")), 0, True)
        return False

    def process_key_event(self, keyval, keycode, state):
        from gi.repository import Gdk
        ctrl = bool(state & Gdk.ModifierType.CONTROL_MASK)
        alt = bool(state & Gdk.ModifierType.MOD1_MASK)
        if keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter, Gdk.KEY_Escape):
            if self._state == "preview":
                self._send({"type": "trigger", "action": "confirm" if keyval != Gdk.KEY_Escape else "cancel"})
                return True
            if self._state == "recording" and keyval == Gdk.KEY_Escape:
                self._send({"type": "trigger", "action": "cancel"})
                return True
        if keyval == Gdk.KEY_space and ctrl and alt:
            if state & Gdk.ModifierType.RELEASE_MASK:
                if self._hotkey_down:
                    self._hotkey_down = False
                    self._send({"type": "trigger", "action": "release"})
                return True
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
