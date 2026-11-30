import AppKit
import SwiftUI

/// A JSON value for the engine: the string, or null.
func jsonNullable(_ value: String?) -> Any {
    if let value { return value }
    return NSNull()
}

/// Key names as saved in the show ("space", "escape", "f1", "d", ...).
enum KeyName {
    private static let special: [UInt16: String] = [
        49: "space", 53: "escape", 36: "return", 76: "enter", 48: "tab", 51: "delete",
        123: "left", 124: "right", 125: "down", 126: "up",
        122: "f1", 120: "f2", 99: "f3", 118: "f4", 96: "f5", 97: "f6",
        98: "f7", 100: "f8", 101: "f9", 109: "f10", 103: "f11", 111: "f12",
        105: "f13", 107: "f14", 113: "f15",
    ]

    static func name(for event: NSEvent) -> String? {
        if let name = special[event.keyCode] { return name }
        guard let character = event.charactersIgnoringModifiers?.lowercased().first,
              !character.isWhitespace else { return nil }
        return String(character)
    }

    static func display(_ name: String?) -> String {
        guard let name else { return "None" }
        switch name {
        case "space": return "Space"
        case "escape": return "Esc"
        case "return": return "Return"
        case "enter": return "Enter"
        case "tab": return "Tab"
        case "delete": return "Delete"
        case "left": return "←"
        case "right": return "→"
        case "up": return "↑"
        case "down": return "↓"
        default: return name.uppercased()
        }
    }
}

extension AppModel {
    var duckOn: Bool { status?.duck ?? false }

    func duckPress() {
        session.duck(.press)
        refreshStatusNow()
    }

    func duckRelease() {
        session.duck(.release)
        refreshStatusNow()
    }

    func toggleDuck() {
        session.duck(.toggle)
        refreshStatusNow()
    }

    func pauseLast() {
        reportError { try session.pauseLast() }
        refreshStatusNow()
    }

    /// Show-wide live settings (NSNull clears a value).
    func setLiveSettings(_ settings: [String: Any], undo: String) {
        reportError { try session.setLiveSettings(settings) }
        refreshShow(undo: undo)
    }

    /// Handles the Stop All key, the Duck key (down and up, for hold to
    /// talk) and the space bar. Returns whether the event was used.
    func handleKey(_ event: NSEvent) -> Bool {
        guard !suspendHotkeys, !recordingKey,
              let window = event.window, window.isMainWindow,
              window.attachedSheet == nil, NSApp.modalWindow == nil,
              !(window.firstResponder is NSTextView),
              event.modifierFlags.intersection([.command, .option, .control, .shift]).isEmpty,
              let name = KeyName.name(for: event)
        else { return false }

        let down = event.type == .keyDown
        let duckKey = show.controls.duckKey
        if name == duckKey || (name == "space" && show.spaceAction == .duck) {
            if down {
                if !event.isARepeat { duckPress() }
            } else {
                duckRelease()
            }
            return true
        }
        guard down else { return false }
        if name == (show.controls.stopAllKey ?? "escape") {
            if !event.isARepeat { stopAll() }
            return true
        }
        if name == "space" {
            if event.isARepeat { return true }
            switch show.spaceAction {
            case .go: rundownGo()
            case .stopAll: stopAll()
            case .fadeLast: stopLast(fade: true)
            case .stopLast: stopLast(fade: false)
            case .pauseLast: pauseLast()
            case .duck, .nothing: break
            }
            // Swallowed either way, so Space never presses a focused button.
            return true
        }
        return false
    }
}

/// The header's Duck button: tap to toggle, press and hold to duck only
/// while held.
struct DuckButton: View {
    @EnvironmentObject private var model: AppModel
    @State private var pressed = false

    var body: some View {
        Label("Duck", systemImage: model.duckOn ? "speaker.wave.1.fill" : "speaker.wave.1")
            .font(.callout.weight(.semibold))
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(
                model.duckOn ? Color.orange : Color.secondary.opacity(0.18),
                in: RoundedRectangle(cornerRadius: 6)
            )
            .foregroundStyle(model.duckOn ? Color.black : Color.primary)
            .contentShape(Rectangle())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { _ in
                        if !pressed {
                            pressed = true
                            model.duckPress()
                        }
                    }
                    .onEnded { _ in
                        pressed = false
                        model.duckRelease()
                    }
            )
            .help(help)
            .accessibilityLabel(model.duckOn ? "Duck on" : "Duck")
            .accessibilityAddTraits(.isButton)
            .accessibilityAction { model.toggleDuck() }
    }

    private var help: String {
        var text = "Duck everything playing: tap to toggle, hold to duck only while held"
        if let key = model.show.controls.duckKey {
            text += " (\(KeyName.display(key)))"
        } else if model.show.spaceAction == .duck {
            text += " (Space)"
        }
        return text
    }
}

/// Click, then press a key to assign it.
struct KeyRecorder: View {
    @EnvironmentObject private var model: AppModel
    @Binding var key: String?
    var allowNone = true
    @State private var recording = false
    @State private var monitor: Any?

    var body: some View {
        HStack(spacing: 6) {
            Button(recording ? "Press a key…" : KeyName.display(key)) {
                recording ? stop() : start()
            }
            .frame(minWidth: 110)
            if allowNone, key != nil {
                Button {
                    key = nil
                } label: {
                    Image(systemName: "xmark.circle.fill")
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .help("No key")
            }
        }
        .onDisappear(perform: stop)
    }

    private func start() {
        recording = true
        model.recordingKey = true
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            if let name = KeyName.name(for: event), name != "space" {
                key = name
            }
            stop()
            return nil
        }
    }

    private func stop() {
        recording = false
        model.recordingKey = false
        if let monitor {
            NSEvent.removeMonitor(monitor)
        }
        monitor = nil
    }
}

/// Show → Duck, Stop All & Keys…: the Duck button's effect, how Stop All
/// ends things, their keys and MIDI, and what Space does.
struct LiveControlsView: View {
    @EnvironmentObject private var model: AppModel
    @Environment(\.dismiss) private var dismiss

    @State private var duckVolume = true
    @State private var duckDB = -12.0
    @State private var duckFilter = false
    @State private var duckCutoff = 800.0
    @State private var duckFade = 0.5
    @State private var duckKey: String?

    @State private var stopFade = 0.5
    @State private var stopVolume = true
    @State private var stopFilter = false
    @State private var stopCutoff = 300.0
    @State private var stopKey: String? = "escape"

    @State private var space = SpaceAction.go

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Duck, Stop All & Keys").font(.title2.bold())

            GroupBox("Duck button") {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Tap to toggle; press and hold to duck only while held (push to talk). Pads fired while ducked are ducked too. Headphone previews aren't affected.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    HStack {
                        Toggle("Turn down by", isOn: $duckVolume)
                        Slider(value: $duckDB, in: -40 ... -3, step: 1).frame(width: 160).disabled(!duckVolume)
                        Text(String(format: "%.0f dB", duckDB)).monospacedDigit()
                    }
                    HStack {
                        Toggle("Muffle (low-pass) at", isOn: $duckFilter)
                        FrequencySlider(hz: $duckCutoff).disabled(!duckFilter)
                    }
                    HStack {
                        Text("Fade")
                        FadeSecondsField(value: $duckFade)
                        Spacer()
                        Text("Key")
                        KeyRecorder(key: $duckKey)
                        MidiLearnButton(target: "duck", trigger: model.show.controls.duck)
                    }
                    if !duckVolume && !duckFilter {
                        Text("Choose turn down, muffle or both.").font(.caption).foregroundStyle(.orange)
                    }
                }
                .padding(6)
            }

            GroupBox("Stop All") {
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("Over")
                        FadeSecondsField(value: $stopFade)
                        Toggle("fade the volume out", isOn: $stopVolume)
                    }
                    HStack {
                        Toggle("Sweep a low-pass down to", isOn: $stopFilter)
                        FrequencySlider(hz: $stopCutoff).disabled(!stopFilter)
                    }
                    Text(stopSummary)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    HStack {
                        Text("Key")
                        KeyRecorder(key: $stopKey, allowNone: false)
                        MidiLearnButton(target: "stop_all", trigger: model.show.controls.stopAll)
                    }
                }
                .padding(6)
            }

            GroupBox("Space bar") {
                Picker("Space", selection: $space) {
                    ForEach(SpaceAction.allCases, id: \.self) { Text($0.label).tag($0) }
                }
                .labelsHidden()
                .padding(6)
            }

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Apply") {
                    apply()
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(!duckVolume && !duckFilter)
            }
        }
        .padding(20)
        .frame(width: 600)
        .onAppear(perform: load)
    }

    private var stopSummary: String {
        switch (stopVolume, stopFilter) {
        case (true, true): return "Everything fades out and muffles together, then stops."
        case (true, false): return "Everything fades out, then stops."
        case (false, true): return "Everything muffles at full volume, then stops."
        case (false, false): return "Everything plays on for the fade time, then stops."
        }
    }

    private func load() {
        let show = model.show
        duckVolume = show.duck.db != nil
        duckDB = Double(show.duck.db ?? -12)
        duckFilter = show.duck.cutoffHz != nil
        duckCutoff = Double(show.duck.cutoffHz ?? 800)
        duckFade = show.duck.fade
        duckKey = show.controls.duckKey
        stopFade = show.stopAllFade
        stopVolume = show.stopAllStyle.volume
        stopFilter = show.stopAllStyle.cutoffHz != nil
        stopCutoff = Double(show.stopAllStyle.cutoffHz ?? 300)
        stopKey = show.controls.stopAllKey ?? "escape"
        space = show.spaceAction
    }

    private func apply() {
        var duck = DuckSettings()
        duck.db = duckVolume ? Float(duckDB) : nil
        duck.cutoffHz = duckFilter ? Float(duckCutoff) : nil
        duck.fade = max(duckFade, 0)
        var stop = StopAllStyle()
        stop.volume = stopVolume
        stop.cutoffHz = stopFilter ? Float(stopCutoff) : nil
        func json<T: Encodable>(_ value: T) -> Any {
            (try? JSONSerialization.jsonObject(with: JSONEncoder().encode(value))) ?? NSNull()
        }
        let stopAllKey = jsonNullable(stopKey == "escape" ? nil : stopKey)
        model.setLiveSettings(
            [
                "duck": json(duck),
                "stop_all_style": json(stop),
                "space_action": space.rawValue,
                "duck_key": jsonNullable(duckKey),
                "stop_all_key": stopAllKey,
            ],
            undo: "Duck & Stop All"
        )
        if abs(stopFade - model.show.stopAllFade) > 0.001 {
            model.setStopAllFade(max(stopFade, 0))
        }
    }
}

/// A logarithmic slider for a cutoff frequency.
struct FrequencySlider: View {
    @Binding var hz: Double

    var body: some View {
        HStack {
            Slider(
                value: Binding(get: { log10(hz) }, set: { hz = pow(10, $0).rounded() }),
                in: log10(100)...log10(12_000)
            )
            .frame(width: 160)
            Text(hz >= 1000 ? String(format: "%.1f kHz", hz / 1000) : String(format: "%.0f Hz", hz))
                .monospacedDigit()
                .frame(width: 70, alignment: .leading)
        }
    }
}

struct FadeSecondsField: View {
    @Binding var value: Double

    var body: some View {
        HStack(spacing: 4) {
            TextField("", value: $value, format: .number.precision(.fractionLength(0...2)))
                .textFieldStyle(.roundedBorder)
                .frame(width: 55)
            Text("s").foregroundStyle(.secondary)
        }
    }
}

/// Learn (or clear) the MIDI trigger for a show control.
struct MidiLearnButton: View {
    @EnvironmentObject private var model: AppModel
    let target: String
    let trigger: MidiTrigger?

    var body: some View {
        HStack(spacing: 4) {
            Button(model.learningTarget == target ? "Waiting for MIDI…" : (trigger.map { "MIDI: \($0.label)" } ?? "Learn MIDI")) {
                model.learnMIDI(target)
            }
            if trigger != nil {
                Button {
                    model.clearMIDI(target)
                } label: {
                    Image(systemName: "xmark.circle.fill")
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .help("Clear the MIDI trigger")
            }
        }
    }
}

// MARK: - Labels, text colour, played picture

extension AppModel {
    /// The played-pads picture (cached like pad pictures).
    var playedImage: NSImage? {
        guard let stored = show.playedImage else { return nil }
        var probe = CueDoc(slot: -1)
        probe.image = stored
        return padImage(for: probe)
    }

    /// Asks for a label's text; nil if cancelled.
    private func askLabelText(_ title: String, current: String) -> String? {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = "A label is a heading button with no sound, for example \"WALK-UPS\"."
        let field = NSTextField(string: current)
        field.frame = NSRect(x: 0, y: 0, width: 260, height: 24)
        alert.accessoryView = field
        alert.addButton(withTitle: "OK")
        alert.addButton(withTitle: "Cancel")
        alert.window.initialFirstResponder = field
        guard alert.runModal() == .alertFirstButtonReturn else { return nil }
        let text = field.stringValue.trimmingCharacters(in: .whitespaces)
        return text.isEmpty ? nil : text
    }

    func addLabel(at slot: Int) {
        guard let text = askLabelText("New Label", current: "") else { return }
        var cue = CueDoc(slot: slot)
        cue.title = text
        cue.label = true
        cue.color = "gray"
        updateCue(cue, undo: "Add Label")
    }

    func renameLabel(_ slot: Int) {
        guard var cue = show.cue(at: slot), cue.label,
              let text = askLabelText("Rename Label", current: cue.title) else { return }
        cue.title = text
        updateCue(cue, undo: "Rename Label")
    }

    func setLabelColors(_ slot: Int, color: String) {
        guard var cue = show.cue(at: slot) else { return }
        cue.color = color
        updateCue(cue, undo: "Label Colour")
    }

    func setTextColor(_ slot: Int, _ color: String?) {
        guard var cue = show.cue(at: slot) else { return }
        cue.textColor = color
        updateCue(cue, undo: "Text Colour")
    }
}
