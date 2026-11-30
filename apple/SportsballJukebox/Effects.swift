import SwiftUI

/// The pad editor's "Tempo & FX" button: tempo or Fit To Time (no change
/// in pitch), reverb, and AutoLoop Tail. Nothing changes the file: the
/// pad is processed when it's saved and plays the result.
struct EffectsButton: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    @State private var showing = false

    var body: some View {
        Button {
            showing.toggle()
        } label: {
            Label(isOn ? "Tempo & FX ●" : "Tempo & FX", systemImage: "metronome")
        }
        .help(summary)
        .disabled(draft.playlist != nil)
        .popover(isPresented: $showing, arrowEdge: .bottom) {
            EffectsEditor(draft: $draft)
                .environmentObject(model)
        }
    }

    private var isOn: Bool {
        draft.fitSeconds != nil || (draft.tempo.map { abs($0 - 1) > 0.0001 } ?? false) || draft.reverb != nil
    }

    private var summary: String {
        var parts: [String] = []
        if let fit = draft.fitSeconds { parts.append("fit to \(formatTime(fit))") }
        else if let tempo = draft.tempo, abs(tempo - 1) > 0.0001 { parts.append(String(format: "%.0f %% speed", tempo * 100)) }
        if let reverb = draft.reverb { parts.append(String(format: "reverb %.0f %%", reverb.mix * 100)) }
        return parts.isEmpty ? "Tempo, Fit To Time, reverb and AutoLoop Tail" : parts.joined(separator: ", ")
    }
}

private enum TempoMode: String, CaseIterable {
    case normal = "Normal"
    case speed = "Speed"
    case fit = "Fit To Time"
}

struct EffectsEditor: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    @State private var mode = TempoMode.normal
    @State private var fitMinutes = 0
    @State private var fitSeconds = 30.0
    @State private var looking = false
    @State private var loopMessage: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Tempo & FX").font(.headline)

            VStack(alignment: .leading, spacing: 8) {
                Picker("Tempo", selection: $mode) {
                    ForEach(TempoMode.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .onChange(of: mode) { _, newMode in applyMode(newMode) }

                switch mode {
                case .normal:
                    Text("Plays at its own speed.").font(.caption).foregroundStyle(.secondary)
                case .speed:
                    HStack {
                        Slider(value: speedBinding, in: 0.5...2.0, step: 0.01).frame(width: 220)
                        Text(String(format: "%.0f %%", (draft.tempo ?? 1) * 100))
                            .monospacedDigit()
                            .frame(width: 50, alignment: .leading)
                        Button("100 %") { draft.tempo = nil }
                    }
                    resultLine(speed: draft.tempo ?? 1)
                case .fit:
                    HStack {
                        Text("Make it")
                        Stepper(value: $fitMinutes, in: 0...59) {
                            Text("\(fitMinutes) min").monospacedDigit()
                        }
                        TextField("", value: $fitSeconds, format: .number.precision(.fractionLength(0...1)))
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 55)
                        Text("s long")
                    }
                    .onChange(of: fitMinutes) { _, _ in applyFit() }
                    .onChange(of: fitSeconds) { _, _ in applyFit() }
                    if let source = sourceSeconds, let fit = draft.fitSeconds, fit > 0 {
                        resultLine(speed: source / fit)
                    }
                }
                Text("Pitch stays the same. Small changes (±15 %) sound clean; big ones are audible. Markers move with the tempo.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            Divider()

            VStack(alignment: .leading, spacing: 8) {
                Toggle("Reverb", isOn: Binding(
                    get: { draft.reverb != nil },
                    set: { draft.reverb = $0 ? (draft.reverb ?? ReverbDoc()) : nil }
                ))
                if let reverb = draft.reverb {
                    HStack {
                        Text("Amount").frame(width: 60, alignment: .leading)
                        Slider(value: Binding(
                            get: { Double(reverb.mix) },
                            set: { draft.reverb?.mix = Float($0) }
                        ), in: 0.05...0.8)
                        .frame(width: 200)
                        Text(String(format: "%.0f %%", reverb.mix * 100)).monospacedDigit()
                    }
                    HStack {
                        Text("Room").frame(width: 60, alignment: .leading)
                        Slider(value: Binding(
                            get: { Double(reverb.size) },
                            set: { draft.reverb?.size = Float($0) }
                        ), in: 0...1)
                        .frame(width: 200)
                        Text(reverb.size < 0.33 ? "Small" : reverb.size < 0.66 ? "Hall" : "Arena")
                    }
                }
            }

            Divider()

            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Menu("AutoLoop Tail") {
                        ForEach([15.0, 30.0, 60.0], id: \.self) { seconds in
                            Button("Search the last \(Int(seconds)) seconds") { findLoop(window: seconds) }
                        }
                    }
                    .fixedSize()
                    .disabled(looking || model.show.cue(at: draft.slot) == nil)
                    if looking { ProgressView().controlSize(.small) }
                }
                Text(loopMessage ?? "Finds the longest seamless loop near the end (before any fade-out) and adds a loop marker: the track plays normally to there, then repeats until stopped. Uses the pad as last saved.")
                    .font(.caption)
                    .foregroundStyle(loopMessage == nil ? .secondary : .primary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(16)
        .frame(width: 440)
        .onAppear(perform: load)
    }

    /// The pad's length at normal speed, from its clips.
    private var sourceSeconds: Double? {
        let ends = draft.clips.compactMap { clip -> Double? in
            guard let duration = model.durations[clip.file] else { return nil }
            return clip.start + (clip.length ?? max(duration - clip.offset, 0))
        }
        return ends.max()
    }

    private func resultLine(speed: Double) -> some View {
        Group {
            if let source = sourceSeconds {
                let clamped = min(max(speed, 0.5), 2.0)
                let warning = abs(clamped - speed) > 0.0001 ? " (too far: limited to 50–200 %)" : ""
                Text("\(formatTime(source)) → \(formatTime(source / clamped)) at \(String(format: "%.0f", clamped * 100)) %\(warning)")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(warning.isEmpty ? Color.secondary : Color.orange)
            }
        }
    }

    private var speedBinding: Binding<Double> {
        Binding(
            get: { draft.tempo ?? 1 },
            set: { draft.tempo = abs($0 - 1) < 0.005 ? nil : $0 }
        )
    }

    private func load() {
        if let fit = draft.fitSeconds {
            mode = .fit
            fitMinutes = Int(fit) / 60
            fitSeconds = fit - Double(fitMinutes * 60)
        } else if draft.tempo != nil {
            mode = .speed
        } else {
            mode = .normal
            if let source = sourceSeconds {
                fitMinutes = Int(source) / 60
                fitSeconds = (source - Double(fitMinutes * 60)).rounded()
            }
        }
    }

    private func applyMode(_ mode: TempoMode) {
        switch mode {
        case .normal:
            draft.tempo = nil
            draft.fitSeconds = nil
        case .speed:
            draft.fitSeconds = nil
        case .fit:
            draft.tempo = nil
            applyFit()
        }
    }

    private func applyFit() {
        guard mode == .fit else { return }
        let total = Double(fitMinutes * 60) + max(fitSeconds, 0)
        draft.fitSeconds = total > 0.5 ? total : nil
    }

    private func findLoop(window: Double) {
        looking = true
        loopMessage = "Listening…"
        let session = model.session
        let slot = draft.slot
        Task.detached(priority: .userInitiated) {
            let outcome = Result<EngineSession.AutoLoopResult?, Error>(catching: { try session.autoLoop(slot: slot, window: window) })
            await MainActor.run {
                looking = false
                switch outcome {
                case .failure(let error):
                    loopMessage = error.localizedDescription
                case .success(nil):
                    loopMessage = "No seamless loop found in the last \(Int(window)) seconds. Try a longer search, or place a loop marker by hand."
                case .success(let found?):
                    addLoop(found)
                }
            }
        }
    }

    private func addLoop(_ found: EngineSession.AutoLoopResult) {
        // Replace an earlier AutoLoop marker rather than stacking them.
        draft.markers.removeAll { $0.name == "AutoLoop" }
        let marker = MarkerDoc(
            id: draft.nextMarkerID,
            name: "AutoLoop",
            time: found.end,
            action: ActionDoc(kind: .loop, to: TargetDoc(time: found.start, marker: nil), count: nil, seconds: nil)
        )
        draft.markers.append(marker)
        draft.markers.sort { $0.time < $1.time }
        loopMessage = String(
            format: "Added a loop from %@ back to %@ (%@ long, %.0f %% match). Drag the marker or its target on the timeline to adjust.",
            formatTime(found.end), formatTime(found.start), formatTime(found.end - found.start), found.score * 100
        )
    }
}
