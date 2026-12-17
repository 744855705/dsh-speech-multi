/**
 * The BlueZ driver: one Python process that owns the D-Bus conversation.
 *
 * Kept as data rather than a platform file because it is not TypeScript and
 * cannot be unit-tested — its contract is the line protocol it speaks, which the
 * host side checks. The four characteristic UUIDs are substituted by the caller,
 * so the protocol's identifiers have one definition in this repository instead
 * of a copy inside this string.
 */

/** Substituted in place of `__UUIDS__` before the driver runs. */
export const DRIVER_UUID_PLACEHOLDER = '__UUIDS__'

/** The driver source, in the language BlueZ documents it. */
export const BLUEZ_DRIVER = String.raw`import sys, json, dbus
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

ADDRESS = sys.argv[1].upper()
# Substituted below, so the protocol's identifiers have one definition in the
# repository rather than a copy inside this string.
SERVICE, TX, AUDIO, CTL = __UUIDS__

DBusGMainLoop(set_as_default=True)
bus = dbus.SystemBus()
mgr = dbus.Interface(bus.get_object('org.bluez', '/'), 'org.freedesktop.DBus.ObjectManager')
objects = mgr.GetManagedObjects()

device = None
for path in objects:
    if path.upper().endswith('DEV_' + ADDRESS.replace(':', '_')):
        device = path
if device is None:
    print(json.dumps({'event': 'error', 'reason': 'device not found'}), flush=True)
    sys.exit(2)

chars = {}
for path, obj in objects.items():
    if not path.startswith(device) or 'org.bluez.GattCharacteristic1' not in obj:
        continue
    uuid = str(obj['org.bluez.GattCharacteristic1'].get('UUID', '')).lower()
    chars[uuid] = path

for need in (TX, AUDIO, CTL):
    if need not in chars:
        print(json.dumps({'event': 'error', 'reason': 'missing characteristic ' + need}), flush=True)
        sys.exit(3)

tx = dbus.Interface(bus.get_object('org.bluez', chars[TX]), 'org.bluez.GattCharacteristic1')
audio = dbus.Interface(bus.get_object('org.bluez', chars[AUDIO]), 'org.bluez.GattCharacteristic1')
ctl = dbus.Interface(bus.get_object('org.bluez', chars[CTL]), 'org.bluez.GattCharacteristic1')

def address_from_path(path):
    for part in (path or '').split('/'):
        if not part.upper().startswith('DEV_'):
            continue
        octets = part[4:].upper().split('_')
        if len(octets) == 6 and all(len(octet) == 2 and all(c in '0123456789ABCDEF' for c in octet) for octet in octets):
            return ':'.join(octets)
    return None

def emit(kind, data, channel=None, address=None):
    message = {'event': kind, 'data': ''.join('%02x' % b for b in data)}
    if channel is not None:
        message['channel'] = channel
    if address is not None:
        message['address'] = address
    print(json.dumps(message), flush=True)

notify_paths = set()
for path, obj in objects.items():
    if 'org.bluez.GattCharacteristic1' not in obj:
        continue
    uuid = str(obj['org.bluez.GattCharacteristic1'].get('UUID', '')).lower()
    if uuid in (AUDIO, CTL):
        notify_paths.add(path)

# Every notification is forwarded untouched with the handle and actual device
# address it arrived on. Audio and control arrive on the same object and audio
# payloads start with arbitrary bytes, so classification belongs where it can be
# tested; the host's shared device-assignment rule drops frames from another
# remote. The same is true of dropping a notification a stack delivered twice —
# that rule is per handle and lives where it can be tested.
def on_props(_iface, changed, _invalid, path=None):
    if path not in notify_paths:
        return
    if 'Value' not in changed:
        return
    data = bytes(changed['Value'])
    if not data:
        return
    address = address_from_path(path)
    if address is None:
        return
    emit('frame', data, path, address)

# Notifications arrive as PropertiesChanged on the characteristic object.
# Deduplication is keyed on that path rather than on the payload alone: the
# audio stream runs at about 62 packets a second and silent ADPCM frames are
# byte-identical, so a global slot would drop every other packet as a
# duplicate. Per-path slots also keep a control frame from evicting an audio
# frame that happened to carry the same bytes.
bus.add_signal_receiver(on_props, dbus_interface='org.freedesktop.DBus.Properties',
                        signal_name='PropertiesChanged',
                        path_keyword='path',
                        arg0='org.bluez.GattCharacteristic1')
# Both characteristics must be subscribed: the capability reply arrives on
# control, and without it no frame size is ever known, so every audio frame
# would be discarded before decoding. They are separate handles on this
# remote, so subscribing each one delivers each value exactly once.
audio.StartNotify()
ctl.StartNotify()
print(json.dumps({'event': 'ready'}), flush=True)

def on_stdin(stream, _cond):
    line = stream.readline()
    if not line:
        loop.quit()
        return False
    try:
        verb, _, hexdata = line.strip().partition(' ')
        payload = dbus.ByteArray(bytes.fromhex(hexdata)) if hexdata else dbus.ByteArray()
        if verb == 'write':
            tx.WriteValue(payload, dbus.Dictionary({'type': dbus.String('command')}, signature='sv'))
        elif verb == 'quit':
            loop.quit()
            return False
    except Exception as error:
        print(json.dumps({'event': 'error', 'reason': str(error)}), flush=True)
    return True

GLib.io_add_watch(sys.stdin, GLib.IO_IN, on_stdin)
loop = GLib.MainLoop()
loop.run()`
