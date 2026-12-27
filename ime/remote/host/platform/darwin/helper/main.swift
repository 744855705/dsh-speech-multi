// The macOS helper: one process that owns both Bluetooth links.
//
// The Host is Node, and neither CoreBluetooth nor IOHID is reachable from it
// without a native bridge. So the same shape the Linux transport uses — a child
// process speaking one line at a time — is used here, with Swift underneath
// instead of Python over D-Bus.
//
// Modes:
//
//   g9n9n-helper voice <address> <peripheralId>  ATVV audio + control notifications
//   g9n9n-helper keys <address>                  raw HID input reports
//   g9n9n-helper identity <address>              Bluetooth address -> CoreBluetooth UUID
//   g9n9n-helper access                          whether Input Monitoring was granted
//
// There used to be a `list` mode answering "what is connected". It was dead: the
// host discovers remotes from system_profiler, which already prints the address
// and the name, and nothing ever parsed its `devices` line. Dead code in a native
// helper is not free—it is compiled, shipped, and read by whoever comes next.
//
// stdout carries one JSON object per line; stdin accepts "write <hex>" (voice
// only) and "quit". Anything the caller must see arrives as a line, including
// failures, so a broken link can never look like a quiet one.

import Foundation
import CoreBluetooth
import IOKit.hid

let ATVV_SERVICE = CBUUID(string: "AB5E0001-5A21-4F05-BC7D-AF01F617B664")
let ATVV_TRANSMIT = CBUUID(string: "AB5E0002-5A21-4F05-BC7D-AF01F617B664")
let ATVV_AUDIO = CBUUID(string: "AB5E0003-5A21-4F05-BC7D-AF01F617B664")
let ATVV_CONTROL = CBUUID(string: "AB5E0004-5A21-4F05-BC7D-AF01F617B664")

let VENDOR_ID = 0x18D1
let PRODUCT_ID = 0x9450

/// The line terminator, spelled once so the protocol has one definition.
let NEWLINE = String(UnicodeScalar(10)!)

/// Serialises writes to stdout.
///
/// CoreBluetooth delivers on its own queue and IOKit on another, so two callbacks
/// can reach `emit` at the same instant. Interleaved halves of two JSON lines
/// are not JSON, and the host would drop them — losing whichever message was
/// unlucky, including possibly the one that explained a failure.
let outputQueue = DispatchQueue(label: "g9n9n-helper.output")

/// Write one protocol line and flush.
///
/// Everything the Node side reads goes through here, so there is exactly one
/// place that can get the framing wrong.
func emit(_ fields: [String: Any]) {
  guard let data = try? JSONSerialization.data(withJSONObject: fields, options: []),
        let text = String(data: data, encoding: .utf8) else { return }
  outputQueue.sync {
    FileHandle.standardOutput.write((text + NEWLINE).data(using: .utf8)!)
  }
}

func emitError(_ reason: String) {
  emit(["event": "error", "reason": reason])
}

func hex(_ data: Data) -> String {
  return data.map { String(format: "%02x", $0) }.joined()
}

/// Normalise a Bluetooth address printed by IORegistry or the caller.
///
/// IORegistry spells the same address with dashes and lower case, while the
/// profile and discovery use upper-case colon form. One normalised form keeps
/// every comparison meaningful.
func normalizeAddress(_ raw: String) -> String? {
  let digits = raw.filter { $0.isHexDigit }.uppercased()
  guard digits.count == 12 else { return nil }
  var parts: [String] = []
  var index = digits.startIndex
  for _ in 0..<6 {
    let next = digits.index(index, offsetBy: 2)
    parts.append(String(digits[index..<next]))
    index = next
  }
  return parts.joined(separator: ":")
}

/// Resolve one Bluetooth address to the CoreBluetooth peripheral UUID.
///
/// The IOHID device is the one place that carries both `DeviceAddress` and
/// `PhysicalDeviceUniqueID`, and the latter is the UUID CoreBluetooth prints as
/// `CBPeripheral.identifier`. One remote can expose several HID interfaces, but
/// they all name the same unit; two different UUIDs for one address would be an
/// ambiguity, and this returns nil rather than guessing between them.
func remoteIdentity(for rawAddress: String) -> (address: String, peripheral: String)? {
  guard let wanted = normalizeAddress(rawAddress) else { return nil }
  let manager = IOHIDManagerCreate(kCFAllocatorDefault, IOOptionBits(kIOHIDOptionsTypeNone))
  IOHIDManagerSetDeviceMatching(manager, [
    kIOHIDVendorIDKey: VENDOR_ID,
    kIOHIDProductIDKey: PRODUCT_ID,
  ] as CFDictionary)
  let devices = IOHIDManagerCopyDevices(manager) as? Set<IOHIDDevice> ?? []
  var peripherals = Set<String>()
  for device in devices {
    guard let raw = IOHIDDeviceGetProperty(device, "DeviceAddress" as CFString) as? String,
          let address = normalizeAddress(raw), address == wanted,
          let peripheral = IOHIDDeviceGetProperty(device, "PhysicalDeviceUniqueID" as CFString) as? String,
          !peripheral.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
    peripherals.insert(peripheral.uppercased())
  }
  guard peripherals.count == 1, let peripheral = peripherals.first else { return nil }
  return (wanted, peripheral)
}

// MARK: - Voice

/// The ATVV conversation over CoreBluetooth.
///
/// Both notify characteristics are subscribed before the capability request goes
/// out: without the capability reply the frame size is never known, and every
/// audio frame is then dropped before it can be decoded.
final class VoiceLink: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate {
  private let address: String
  private let peripheralId: String
  private var central: CBCentralManager!
  private var peripheral: CBPeripheral?
  private var transmit: CBCharacteristic?
  private var announced = false
  private var quit = false
  /// How many times one characteristic has been re-subscribed for this link.
  ///
  /// A subscription that fails is retried once: the usual cause is a remote that
  /// walked away mid-handshake, and a second attempt is free. Retrying forever
  /// would hide the difference between "the link was unlucky" and "this host can
  /// never subscribe", which is the state that used to hold the process open.
  private var resubscribes: [CBUUID: Int] = [:]

  /// Which notify characteristics the system has actually enabled.
  ///
  /// `setNotifyValue` is asynchronous: it returns before the subscription is
  /// live, and the confirmation arrives later. Announcing readiness on the call
  /// instead of on the confirmation was the bug that made the microphone work
  /// only some of the time — the host wrote its capability request into a link
  /// the remote was not yet listening on, the reply (which the firmware sends
  /// once) was lost, and every audio frame was then discarded for want of a
  /// frame size. Linux never showed this because its helper subscribes and only
  /// then says it is ready.
  private var subscribed: Set<CBUUID> = []

  /// The notify characteristics that must be live before readiness is announced.
  private let requiredSubscriptions: Set<CBUUID> = [ATVV_AUDIO, ATVV_CONTROL]


  init(address: String, peripheralId: String) {
    self.address = address
    self.peripheralId = peripheralId.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
    super.init()
  }

  func start() {
    central = CBCentralManager(delegate: self, queue: nil)
  }

  func stop() {
    quit = true
    if let peripheral = peripheral { central?.cancelPeripheralConnection(peripheral) }
    // Leaving has to happen on the main queue: stdin is read on a background
    // thread, and exiting from there tears the process down while CoreBluetooth
    // is mid-callback on this queue.
    DispatchQueue.main.async { exit(0) }
  }

  /// Report one fatal link problem and leave.
  ///
  /// A process that stays alive but can never become ready is the worst of both
  /// worlds: the host waits out its whole ready deadline, and the user reads the
  /// silence as "the remote does nothing". Leaving turns that into an ordinary
  /// failure the host retries — and the exit code names the cause for a log
  /// reader who arrives after the fact.
  ///
  /// The report is written before the exit, and the exit is scheduled on the main
  /// queue: this is called from a CoreBluetooth callback, and tearing the process
  /// down inside one leaves the stack mid-callback.
  /// @param reason - what went wrong, in words a user can act on.
  private func fail(_ reason: String) {
    guard !quit else { return }
    quit = true
    emitError(reason)
    announced = true
    DispatchQueue.main.async { exit(2) }
  }

  /// Write one command to the remote.
  ///
  /// The write type is a property of the characteristic, not a constant. The
  /// reference remote accepted write-with-response; the 26.5 batch exposes
  /// write-without-response only, and CoreBluetooth rejects the other type with
  /// "Writing is not permitted" before the bytes ever reach the remote. Asking
  /// for what the characteristic declares is what lets the capability request
  /// reach either batch.
  func write(_ data: Data) {
    guard let peripheral = peripheral, let transmit = transmit else { return }
    let type: CBCharacteristicWriteType =
      transmit.properties.contains(.write) ? .withResponse : .withoutResponse
    peripheral.writeValue(data, for: transmit, type: type)
  }

  func centralManagerDidUpdateState(_ central: CBCentralManager) {
    guard central.state == .poweredOn else {
      emitError("Bluetooth is " + VoiceLink.describe(central.state))
      return
    }
    // This remote does not advertise, so scanning finds nothing: it is a BLE HID
    // device the system already holds a connection to. Asking for the peripherals
    // connected to the vendor service is the only way to reach it.
    let candidates = central.retrieveConnectedPeripherals(withServices: [ATVV_SERVICE])
    guard let chosen = VoiceLink.pick(candidates, peripheralId: peripheralId) else {
      emitError(candidates.isEmpty
        ? "the remote is not connected; pair it and wake it in System Settings"
        : "the selected remote " + address + " (" + peripheralId + ") is not connected to CoreBluetooth")
      return
    }
    peripheral = chosen
    chosen.delegate = self
    emit(["event": "bound", "address": address, "peripheral": chosen.identifier.uuidString])
    central.connect(chosen)
  }

  /// Choose the peripheral this process was asked for by its per-host UUID.
  ///
  /// CoreBluetooth gives a per-host UUID, not the Bluetooth address the profile
  /// stores; the host resolves the two through the IOHID device before starting
  /// this process. Matching the exact UUID is the only rule that can tell two
  /// same-name remotes apart; no single-candidate shortcut is allowed, because
  /// that candidate may belong to another consumer.
  static func pick(_ candidates: [CBPeripheral], peripheralId: String) -> CBPeripheral? {
    let wanted = peripheralId.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
    guard wanted != "" else { return nil }
    return candidates.first { $0.identifier.uuidString.uppercased() == wanted }
  }

  static func describe(_ state: CBManagerState) -> String {
    switch state {
    case .poweredOn: return "on"
    case .poweredOff: return "off"
    case .unauthorized: return "not authorized"
    case .unsupported: return "unsupported on this machine"
    case .resetting: return "resetting"
    case .unknown: return "unknown"
    @unknown default: return "in an unknown state"
    }
  }

  func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
    peripheral.discoverServices([ATVV_SERVICE])
  }

  func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
    emitError("the connection to the remote failed: " + (error?.localizedDescription ?? "no reason given"))
  }

  func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
    guard !quit else { return }
    // A sleeping remote closes the link. That is an ordinary end, so it is
    // reported as one — an `error` here reads as a failure and used to have the
    // host tear this process down, which cost a full restart of the link.
    //
    // The helper then reconnects on its own: CoreBluetooth already knows the
    // peripheral, so this is far cheaper than the host spawning a new process,
    // and it keeps the announced-ready state meaningful across a sleep.
    subscribed.removeAll()
    announced = false
    resubscribes.removeAll()
    emit(["event": "ended", "reason": "the remote disconnected"])
    central.connect(peripheral)
  }

  func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
    if let error = error {
      emitError("discovering services failed: " + error.localizedDescription)
      return
    }
    guard let service = (peripheral.services ?? []).first(where: { $0.uuid == ATVV_SERVICE }) else {
      emitError("the remote does not expose the ATVV service")
      return
    }
    peripheral.discoverCharacteristics([ATVV_TRANSMIT, ATVV_AUDIO, ATVV_CONTROL], for: service)
  }

  func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
    if let error = error {
      emitError("discovering characteristics failed: " + error.localizedDescription)
      return
    }
    for characteristic in service.characteristics ?? [] {
      if characteristic.uuid == ATVV_TRANSMIT { transmit = characteristic }
      if characteristic.uuid == ATVV_AUDIO || characteristic.uuid == ATVV_CONTROL {
        // Subscribing is a request, not a result. Readiness waits for
        // didUpdateNotificationStateFor, which is the only signal that the
        // remote will actually hear a write.
        peripheral.setNotifyValue(true, for: characteristic)
      }
    }
    // The callbacks can arrive in either order, so the check runs after each
    // one rather than in a fixed sequence.
    announceIfReady()
  }

  func peripheral(
    _ peripheral: CBPeripheral,
    didUpdateNotificationStateFor characteristic: CBCharacteristic,
    error: Error?
  ) {
    let id = characteristic.uuid
    if let error = error {
      // A failed subscription used to be reported and then forgotten. The helper
      // stayed alive, `announceIfReady()` could never be satisfied because the
      // subscription was never re-requested, and the Node side sat on its twenty
      // second ready deadline for a link that had already failed. The page read
      // that as "the remote does nothing".
      //
      // One retry covers the ordinary cause — the remote walked away or slept
      // mid-handshake. If the retry fails too, this link cannot carry audio at
      // all: say so once and leave, so the host reconnects with a fresh process
      // instead of waiting out a deadline that can no longer be met.
      let reason = "could not subscribe to " + id.uuidString.prefix(8) + ": " + error.localizedDescription
      let attempts = resubscribes[id, default: 0]
      if attempts < 1 {
        resubscribes[id] = attempts + 1
        emit(["event": "log", "reason": reason + "; retrying the subscription"])
        peripheral.setNotifyValue(true, for: characteristic)
        return
      }
      fail(reason)
      return
    }
    if characteristic.isNotifying {
      subscribed.insert(id)
    } else {
      subscribed.remove(id)
    }
    announceIfReady()
  }

  /// Announce readiness once the link can actually carry the conversation.
  ///
  /// Both conditions are required: a transmit handle to write through, and a
  /// live subscription on each notify characteristic so the reply is heard.
  /// Announcing before the second one is what made dictation work only
  /// sometimes, because the capability request and its single reply raced.
  private func announceIfReady() {
    guard !announced else { return }
    guard transmit != nil else { return }
    guard requiredSubscriptions.isSubset(of: subscribed) else { return }
    announced = true
    emit([
      "event": "ready",
      "address": address,
      "peripheral": peripheral?.identifier.uuidString ?? peripheralId,
    ])
  }

  func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
    guard peripheral.identifier.uuidString.uppercased() == peripheralId else { return }
    guard let value = characteristic.value, !value.isEmpty else { return }
    // Audio and control are separate handles here, and both are forwarded: the
    // decoder tells them apart by frame length, which is the one rule that can
    // be tested without a remote attached. The handle travels with the frame so
    // the host can drop a notification the stack delivered twice — that rule is
    // per handle, and it belongs where it can be tested.
    emit([
      "event": "frame",
      "data": hex(value),
      "channel": characteristic.uuid.uuidString,
      "address": address,
      "peripheral": peripheral.identifier.uuidString,
    ])
  }

  /// Report a write the stack or the remote refused.
  ///
  /// A rejected capability request used to be invisible: the host kept waiting
  /// for a reply that could never come, and every audio frame was then dropped
  /// for want of a frame size. `log` rather than `error` on purpose — an
  /// `error` after ready tears the link down, and a write this characteristic
  /// cannot accept is a bug to report, not a reason to lose the remote.
  func peripheral(
    _ peripheral: CBPeripheral,
    didWriteValueFor characteristic: CBCharacteristic,
    error: Error?
  ) {
    guard let error = error else { return }
    emit(["event": "log", "reason": "write to \(characteristic.uuid.uuidString.prefix(8)) failed: \(error.localizedDescription)"])
  }
}

// MARK: - Keys

/// The raw HID report stream.
///
/// The system parses this remote into a consumer page that produces no key
/// codes, so the reports are taken exactly as they arrive and decoded by the
/// shared table in host/devices/g9n9n.ts. Nothing about which key means what
/// lives here.
final class KeyLink {
  private let manager: IOHIDManager
  private let address: String
  private var reports = 0

  init(address: String) {
    self.address = normalizeAddress(address) ?? address.uppercased()
    manager = IOHIDManagerCreate(kCFAllocatorDefault, IOOptionBits(kIOHIDOptionsTypeNone))
  }

  func start() {
    // Ask, then check. Checking alone reports a state the user cannot act on: an
    // application that never asked does not appear in the Input Monitoring list at
    // all, so the instruction would point at a row that does not exist.
    let access = IOHIDCheckAccess(kIOHIDRequestTypeListenEvent)
    guard access == kIOHIDAccessTypeGranted else {
      _ = IOHIDRequestAccess(kIOHIDRequestTypeListenEvent)
      emitError(access == kIOHIDAccessTypeDenied
        ? "Input Monitoring is denied for this process; grant it in System Settings - Privacy & Security and restart DSH"
        : "Input Monitoring has not been granted yet; allow DeepSeek Harness in System Settings - Privacy & Security, then restart DSH")
      return
    }

    IOHIDManagerSetDeviceMatching(manager, [
      kIOHIDVendorIDKey: VENDOR_ID,
      kIOHIDProductIDKey: PRODUCT_ID,
    ] as CFDictionary)

    let devices = IOHIDManagerCopyDevices(manager) as? Set<IOHIDDevice> ?? []
    let present = devices.contains { device in
      guard let raw = IOHIDDeviceGetProperty(device, "DeviceAddress" as CFString) as? String,
            let candidate = normalizeAddress(raw) else { return false }
      return candidate == address
    }
    guard present else {
      emitError("the selected remote " + address + " is not connected; pair it and wake it in System Settings")
      return
    }

    IOHIDManagerRegisterInputReportCallback(manager, { context, _, sender, _, _, report, length in
      guard let context = context, let sender = sender else { return }
      let link = Unmanaged<KeyLink>.fromOpaque(context).takeUnretainedValue()
      let device = Unmanaged<IOHIDDevice>.fromOpaque(sender).takeUnretainedValue()
      link.deliver(device, report, length: length)
    }, Unmanaged.passUnretained(self).toOpaque())

    let opened = IOHIDManagerOpen(manager, IOOptionBits(kIOHIDOptionsTypeNone))
    guard opened == kIOReturnSuccess else {
      emitError("the key device could not be opened: " + String(format: "0x%08x", UInt32(bitPattern: opened)))
      return
    }
    // The manager is scheduled after it opened, so a report that arrives during
    // start-up is queued by IOKit rather than lost.
    IOHIDManagerScheduleWithRunLoop(manager, CFRunLoopGetMain(), CFRunLoopMode.defaultMode.rawValue)
    emit(["event": "ready"])
  }

  /// Hand one report to the host.
  ///
  /// The length is whatever the firmware sent. This batch sends three bytes, and
  /// if a macOS build ever filters those out the absence is visible in the host
  /// log rather than as a remote that silently does nothing.
  func deliver(_ device: IOHIDDevice, _ report: UnsafePointer<UInt8>, length: CFIndex) {
    // Another same-model remote produces reports on this manager too; only the
    // device whose address was selected may contribute a key.
    guard let raw = IOHIDDeviceGetProperty(device, "DeviceAddress" as CFString) as? String,
          let found = normalizeAddress(raw), found == address else { return }
    guard length > 0 else { return }
    let data = Data(bytes: report, count: length)
    reports += 1
    var fields: [String: Any] = ["event": "report", "data": hex(data), "address": found]
    if let peripheral = IOHIDDeviceGetProperty(device, "PhysicalDeviceUniqueID" as CFString) as? String,
       !peripheral.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
      fields["peripheral"] = peripheral.uppercased()
    }
    emit(fields)
  }

  func stop() {
    IOHIDManagerClose(manager, IOOptionBits(kIOHIDOptionsTypeNone))
    exit(0)
  }
}

// MARK: - Entry

let arguments = CommandLine.arguments
guard arguments.count >= 2 else {
  emitError("usage: g9n9n-helper <voice|keys|identity|access> [address] [peripheralId]")
  exit(2)
}

let mode = arguments[1]
let address = arguments.count >= 3 ? arguments[2] : ""

switch mode {
case "identity":
  if let identity = remoteIdentity(for: address) {
    emit(["event": "identity", "address": identity.address, "peripheral": identity.peripheral])
    exit(0)
  }
  emitError("the selected remote " + address + " is not connected or its identity could not be resolved")
  exit(2)

case "access":
  // The real permission answer, measured rather than assumed: 0 granted,
  // 1 denied, 2 not decided yet. The keys cannot be read in any but the first.
  //
  // The request is issued here too: it is what adds this application to the
  // Input Monitoring list, and asking only when it would fail leaves the user
  // with an instruction and no row to follow it to.
  let state = IOHIDCheckAccess(kIOHIDRequestTypeListenEvent)
  if state != kIOHIDAccessTypeGranted { _ = IOHIDRequestAccess(kIOHIDRequestTypeListenEvent) }
  emit([
    "event": "access",
    "inputMonitoring": state == kIOHIDAccessTypeGranted ? "granted"
      : state == kIOHIDAccessTypeDenied ? "denied" : "undecided",
  ])
  exit(0)

case "voice":
  let peripheralId = arguments.count >= 4 ? arguments[3] : ""
  let link = VoiceLink(address: address, peripheralId: peripheralId)
  link.start()
  // Commands arrive on stdin from the Node side, on their own thread so the
  // CoreBluetooth queue is never blocked by a blocking read.
  DispatchQueue.global().async {
    while let line = readLine(strippingNewline: true) {
      let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
      guard let verb = parts.first else { continue }
      if verb == "quit" { link.stop() }
      if verb == "write", parts.count == 2, let data = Data(hexString: parts[1]) { link.write(data) }
    }
    link.stop()
  }
  RunLoop.main.run()

case "keys":
  let link = KeyLink(address: address)
  link.start()
  DispatchQueue.global().async {
    while let line = readLine(strippingNewline: true) {
      if line == "quit" { link.stop() }
    }
    link.stop()
  }
  RunLoop.main.run()

default:
  emitError("unknown mode " + mode)
  exit(2)
}

extension Data {
  /// Decode the lower-case hex the protocol carries.
  init?(hexString: String) {
    let characters = Array(hexString)
    guard characters.count % 2 == 0 else { return nil }
    var bytes = [UInt8]()
    bytes.reserveCapacity(characters.count / 2)
    var index = 0
    while index < characters.count {
      guard let byte = UInt8(String(characters[index...index + 1]), radix: 16) else { return nil }
      bytes.append(byte)
      index += 2
    }
    self = Data(bytes)
  }
}
