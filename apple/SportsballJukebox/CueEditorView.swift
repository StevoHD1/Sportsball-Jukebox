import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// What is selected in the editor.
enum EditorSelection: Equatable {
    case clip(Int)
    case marker(UInt64)
}

/// Edits one pad: its settings, its clips on a timeline, and markers with
/// actions (jump, loop, pause, stop, fade). Changes are applied when you
/// play from the editor or press Done.
struct CueEditorView: View {
    @EnvironmentObject private var model: AppModel
    @Environment(\.dismiss) private var dismiss
    let slot: Int

    @State private var draft: CueDoc
    @State private var original: CueDoc
    @State private var selection: EditorSelection?
    @State private var cursor: Double = 0
    @State private var pointsPerSecond: Double = 60
    @State private var showLibrary = false
    @State private var loaded = false

    init(slot: Int) {
        self.slot = slot
        _draft = State(initialValue: CueDoc(slot: slot))
        _original = State(initialValue: CueDoc(slot: slot))
    }

    private var isDirty: Bool { draft != original }
    private var state: CueStatus { model.state(of: slot) }

    var body: some View {
        VStack(spacing: 0) {
            EditorHeader(draft: $draft, outputs: model.show.outputs, conflict: hotkeyConflict)
                .padding([.horizontal, .top], 16)
            PlaybackRow(draft: $draft, channels: outputChannels)
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
            Divider()
            if draft.playlist != nil {
                PlaylistEditor(
                    draft: $draft,
                    currentItem: state.playing ? state.item : nil,
                    onPlay: { play(from: 0) },
                    onSkip: {
                        apply()
                        model.skip(slot)
                    },
                    onStop: { model.stop(slot, fade: false) }
                )
                .frame(minHeight: 390)
            } else {
                HStack(spacing: 0) {
                    VStack(spacing: 0) {
                        EditorToolbar(
                            cursor: cursor,
                            pointsPerSecond: $pointsPerSecond,
                            showLibrary: $showLibrary,
                            isPlaying: state.playing,
                            onAddClip: addClip,
                            onAddMarker: addMarker,
                            onPlayFromCursor: { play(from: cursor) },
                            onPlayFromStart: { play(from: 0) },
                            onStop: { model.stop(slot, fade: false) }
                        )
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        CueTimeline(
                            draft: $draft,
                            selection: $selection,
                            cursor: $cursor,
                            pointsPerSecond: pointsPerSecond,
                            playhead: state.playing ? state.position : nil,
                            onDropFiles: addClips
                        )
                        .frame(minHeight: 220)
                        Divider()
                        InspectorView(draft: $draft, selection: $selection)
                            .frame(height: 170)
                            .padding(.horizontal, 16)
                    }
                    if showLibrary {
                        Divider()
                        // Drag files from here onto the timeline (the main
                        // window's library can't be reached while this sheet is
                        // open).
                        LibraryView()
                            .frame(maxHeight: .infinity)
                    }
                }
            }
            Divider()
            footer
                .padding(16)
        }
        .frame(minWidth: showLibrary ? 1270 : 980, minHeight: 680)
        .onAppear(perform: load)
        .onChange(of: draft.clips.map(\.file)) { _, files in
            files.forEach(model.loadAudioInfo(for:))
        }
    }

    private var footer: some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(model.problems(for: slot), id: \.self) { problem in
                    Label(problem, systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                        .font(.callout)
                }
                if isDirty {
                    Text("Unapplied changes — they apply when you play or press Done.")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
            }
            Spacer()
            Button {
                apply()
                model.preview(slot)
            } label: {
                Label("Preview", systemImage: "headphones")
            }
            .disabled(!model.canPreview)
            .help("Hear this pad on the preview output only")
            Button("Cancel") { dismiss() }
                .keyboardShortcut(.cancelAction)
            Button("Done") {
                apply()
                dismiss()
            }
            .keyboardShortcut(.defaultAction)
        }
    }

    /// Channel count of the pad's output device (8 if not known yet).
    private var outputChannels: Int {
        let outputs = model.status?.outputs ?? []
        guard outputs.indices.contains(draft.output) else { return 8 }
        let channels = outputs[draft.output].channels
        return channels > 0 ? channels : 8
    }

    private var hotkeyConflict: String? {
        guard let key = draft.hotkey?.lowercased(), !key.isEmpty else { return nil }
        return model.show.cues
            .first { $0.slot != slot && $0.hotkey?.lowercased() == key }
            .map { "Also used by \"\($0.title)\"" }
    }

    private func load() {
        guard !loaded else { return }
        loaded = true
        if let cue = model.show.cue(at: slot) {
            draft = cue
            original = cue
        }
        draft.clips.map(\.file).forEach(model.loadAudioInfo(for:))
    }

    private func apply() {
        guard isDirty else { return }
        model.updateCue(draft)
        original = draft
    }

    private func play(from seconds: Double) {
        apply()
        // A just-applied cue loads in the background; give it a moment.
        let delay: UInt64 = model.busySlots.contains(slot) ? 300_000_000 : 0
        Task { @MainActor in
            if delay > 0 { try? await Task.sleep(nanoseconds: delay) }
            model.play(slot, from: seconds)
        }
    }

    private func addClip() {
        let panel = NSOpenPanel()
        panel.title = "Add a clip"
        panel.allowedContentTypes = [.audio]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        var clip = ClipDoc(file: url.path)
        clip.start = TimelineMath.contentEnd(of: draft, durations: model.durations)
        draft.clips.append(clip)
        selection = .clip(draft.clips.count - 1)
        model.loadAudioInfo(for: url.path)
    }

    /// Files dropped on the timeline (from the library or Finder) become
    /// clips starting where they were dropped, one after another.
    private func addClips(_ urls: [URL], at seconds: Double) {
        var start = TimelineMath.snap(seconds)
        for url in urls where AppModel.audioExtensions.contains(url.pathExtension.lowercased()) {
            var clip = ClipDoc(file: url.path)
            clip.start = start
            draft.clips.append(clip)
            model.loadAudioInfo(for: url.path)
            start += model.durations[url.path] ?? 0
        }
        if !draft.clips.isEmpty {
            selection = .clip(draft.clips.count - 1)
        }
    }

    private func addMarker() {
        let marker = MarkerDoc(
            id: draft.nextMarkerID,
            name: "Marker \(draft.markers.count + 1)",
            time: cursor,
            action: ActionDoc(kind: .loop, to: TargetDoc(time: 0, marker: nil), count: nil, seconds: nil)
        )
        draft.markers.append(marker)
        selection = .marker(marker.id)
    }
}

// MARK: - Header

private struct EditorHeader: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    let outputs: [OutputDoc]
    let conflict: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 16) {
                TextField("Title", text: $draft.title)
                    .textFieldStyle(.roundedBorder)
                    .font(.title3)
                    .frame(minWidth: 220, maxWidth: .infinity)

                HStack(spacing: 6) {
                    Text("Key")
                    TextField("", text: hotkey)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 36)
                }

                Picker("Output", selection: $draft.output) {
                    ForEach(Array(outputs.enumerated()), id: \.offset) { index, output in
                        Text(output.name).tag(index)
                    }
                }
                .frame(width: 200)

                ColourMenu(draft: $draft)
                ColorPicker("Custom colour", selection: customColor, supportsOpacity: false)
                    .labelsHidden()
                    .help("Any colour")
                PictureButton(draft: $draft)
                TextColourMenu(value: draft.textColor) { draft.textColor = $0 }
                    .fixedSize()
                    .help("The title's colour; Automatic picks black or white for contrast")
            }

            HStack(spacing: 20) {
                HStack(spacing: 6) {
                    Text("Volume").fixedSize()
                    Slider(value: gain, in: 0...2)
                        .frame(width: 120)
                    Text(gainLabel)
                        .font(.caption.monospacedDigit())
                        .frame(width: 54, alignment: .leading)
                }

                Toggle("Loop", isOn: $draft.loop)
                    .fixedSize()

                EqButton(eq: $draft.eq)
                    .fixedSize()

                EffectsButton(draft: $draft)
                    .fixedSize()

                if model.show.levelMatch != nil {
                    Toggle("Level-match", isOn: $draft.levelMatch)
                        .fixedSize()
                        .help("Off keeps this pad's files at their own level (e.g. a deliberately quiet bed)")
                }

                MidiField(trigger: $draft.midi, slot: draft.slot)

                HStack(spacing: 6) {
                    Text("Sponsor").fixedSize()
                    TextField("none", text: sponsor)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 120)
                }
                .help("Credited in the Game Log's sponsor report each time this pad plays")

                Spacer()

                if let conflict {
                    Label(conflict, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            }
        }
    }

    /// A single lowercase character, or none.
    private var hotkey: Binding<String> {
        Binding(
            get: { draft.hotkey ?? "" },
            set: { text in
                let key = text.trimmingCharacters(in: .whitespaces).lowercased().suffix(1)
                draft.hotkey = key.isEmpty ? nil : String(key)
            }
        )
    }

    private var sponsor: Binding<String> {
        Binding(
            get: { draft.sponsor ?? "" },
            set: { draft.sponsor = $0.trimmingCharacters(in: .whitespaces).isEmpty ? nil : $0 }
        )
    }

    private var gain: Binding<Double> {
        Binding(get: { Double(draft.gain) }, set: { draft.gain = Float($0) })
    }

    private var gainLabel: String {
        draft.gain <= 0.0001 ? "-∞ dB" : String(format: "%+.1f dB", 20 * log10(Double(draft.gain)))
    }

    private var customColor: Binding<Color> {
        Binding(
            get: { PadColor.color(named: draft.color ?? PadColor.blue.rawValue) },
            set: { if let hex = PadColor.hex($0) { draft.color = hex } }
        )
    }
}

// MARK: - Toolbar

private struct EditorToolbar: View {
    let cursor: Double
    @Binding var pointsPerSecond: Double
    @Binding var showLibrary: Bool
    let isPlaying: Bool
    let onAddClip: () -> Void
    let onAddMarker: () -> Void
    let onPlayFromCursor: () -> Void
    let onPlayFromStart: () -> Void
    let onStop: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            Button(action: onAddClip) { Label("Add Clip…", systemImage: "waveform.badge.plus") }
            Toggle(isOn: $showLibrary) { Label("Library", systemImage: "music.note.list") }
                .toggleStyle(.button)
                .help("Show the library; drag files onto the timeline")
            Button(action: onAddMarker) { Label("Add Marker", systemImage: "flag") }
                .help("Adds a marker at the cursor")
            Divider().frame(height: 20)
            Button(action: onPlayFromStart) { Image(systemName: "backward.end.fill") }
                .help("Play from the start")
            Button(action: onPlayFromCursor) { Image(systemName: "play.fill") }
                .help("Play from the cursor")
            Button(action: onStop) { Image(systemName: "stop.fill") }
                .disabled(!isPlaying)
            Text("Cursor \(formatTime(cursor))")
                .font(.callout.monospacedDigit())
                .foregroundStyle(.secondary)
            Spacer()
            Image(systemName: "minus.magnifyingglass")
            Slider(value: $pointsPerSecond, in: 10...400)
                .frame(width: 140)
            Image(systemName: "plus.magnifyingglass")
        }
    }
}

// MARK: - Timeline

enum TimelineMath {
    static func length(of clip: ClipDoc, durations: [String: Double]) -> Double {
        if let length = clip.length { return length }
        guard let duration = durations[clip.file] else { return 0 }
        return max(duration - clip.offset, 0)
    }

    static func contentEnd(of cue: CueDoc, durations: [String: Double]) -> Double {
        let clipEnds = cue.clips.map { $0.start + length(of: $0, durations: durations) }
        let markerTimes = cue.markers.map(\.time)
        return (clipEnds + markerTimes).max() ?? 0
    }

    /// Where a jump/loop marker goes, in seconds.
    static func target(of marker: MarkerDoc, in cue: CueDoc) -> Double? {
        guard marker.action.kind.needsTarget, let to = marker.action.to else { return nil }
        if let id = to.marker {
            return cue.markers.first { $0.id == id }?.time
        }
        return to.time
    }

    /// Snaps to 1/100 s.
    static func snap(_ seconds: Double) -> Double {
        (max(seconds, 0) * 100).rounded() / 100
    }
}

private struct CueTimeline: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    @Binding var selection: EditorSelection?
    @Binding var cursor: Double
    let pointsPerSecond: Double
    let playhead: Double?
    let onDropFiles: ([URL], Double) -> Void
    @State private var isDropTarget = false

    private var width: CGFloat {
        let end = TimelineMath.contentEnd(of: draft, durations: model.durations)
        return max(CGFloat((end + 4) * pointsPerSecond), 800)
    }

    var body: some View {
        GeometryReader { viewport in
        ScrollView([.horizontal, .vertical]) {
            VStack(alignment: .leading, spacing: 0) {
                RulerView(width: width, pointsPerSecond: pointsPerSecond) { seconds in
                    cursor = TimelineMath.snap(seconds)
                }
                MarkerLane(
                    draft: $draft,
                    selection: $selection,
                    width: width,
                    pointsPerSecond: pointsPerSecond
                )
                ForEach(Array(draft.clips.enumerated()), id: \.offset) { index, clip in
                    ClipLane(
                        clip: clip,
                        length: TimelineMath.length(of: clip, durations: model.durations),
                        fileDuration: model.durations[clip.file],
                        waveform: model.waveforms[clip.file],
                        width: width,
                        pointsPerSecond: pointsPerSecond,
                        isSelected: selection == .clip(index),
                        onSelect: { selection = .clip(index) },
                        onMove: { start in
                            if draft.clips.indices.contains(index) {
                                draft.clips[index].start = TimelineMath.snap(start)
                            }
                        }
                    )
                }
                if draft.clips.isEmpty {
                    Text("No clips. Drag audio here from the library or Finder, or use Add Clip….")
                        .foregroundStyle(.secondary)
                        .padding(20)
                }
            }
            .dropDestination(for: URL.self) { urls, location in
                let files = urls.filter(\.isFileURL)
                guard !files.isEmpty else { return false }
                onDropFiles(files, max(Double(location.x) / pointsPerSecond, 0))
                return true
            } isTargeted: { isDropTarget = $0 }
            .overlay {
                if isDropTarget {
                    Rectangle().strokeBorder(Color.accentColor, lineWidth: 2)
                }
            }
            .overlay(alignment: .topLeading) {
                ZStack(alignment: .topLeading) {
                    ForEach(draft.markers) { marker in
                        VLine(color: .yellow.opacity(0.5))
                            .offset(x: CGFloat(marker.time * pointsPerSecond))
                    }
                    VLine(color: .accentColor)
                        .offset(x: CGFloat(cursor * pointsPerSecond))
                    if let playhead {
                        VLine(color: .green, width: 2)
                            .offset(x: CGFloat(playhead * pointsPerSecond))
                    }
                }
                .allowsHitTesting(false)
            }
            // Fill the visible height so short content sits at the top
            // instead of being centred.
            .frame(minHeight: viewport.size.height, alignment: .topLeading)
        }
        }
        .background(Color.black.opacity(0.15))
    }
}

private struct VLine: View {
    let color: Color
    var width: CGFloat = 1

    var body: some View {
        Rectangle()
            .fill(color)
            .frame(width: width)
            .frame(maxHeight: .infinity)
    }
}

private struct RulerView: View {
    let width: CGFloat
    let pointsPerSecond: Double
    let onClick: (Double) -> Void

    var body: some View {
        Canvas { context, size in
            let step = tickStep
            var t = 0.0
            while CGFloat(t * pointsPerSecond) < size.width {
                let x = CGFloat(t * pointsPerSecond)
                var tick = Path()
                tick.move(to: CGPoint(x: x, y: size.height - 8))
                tick.addLine(to: CGPoint(x: x, y: size.height))
                context.stroke(tick, with: .color(.secondary), lineWidth: 1)
                context.draw(
                    Text(formatTime(t)).font(.caption2).foregroundColor(.secondary),
                    at: CGPoint(x: x + 3, y: 2),
                    anchor: .topLeading
                )
                t += step
            }
        }
        .frame(width: width, height: 26)
        .background(Color.secondary.opacity(0.1))
        .contentShape(Rectangle())
        .gesture(SpatialTapGesture().onEnded { value in
            onClick(Double(value.location.x) / pointsPerSecond)
        })
        .help("Click to place the cursor")
    }

    /// Seconds between labelled ticks, keeping labels ~80 pt apart.
    private var tickStep: Double {
        let candidates: [Double] = [0.1, 0.25, 0.5, 1, 2, 5, 10, 15, 30, 60, 120]
        return candidates.first { $0 * pointsPerSecond >= 80 } ?? 300
    }
}

private struct MarkerLane: View {
    @Binding var draft: CueDoc
    @Binding var selection: EditorSelection?
    let width: CGFloat
    let pointsPerSecond: Double

    var body: some View {
        ZStack(alignment: .topLeading) {
            // Arrows from jump/loop markers to their targets.
            Canvas { context, size in
                for marker in draft.markers {
                    guard let target = TimelineMath.target(of: marker, in: draft) else { continue }
                    let from = CGPoint(x: marker.time * pointsPerSecond, y: size.height - 4)
                    let to = CGPoint(x: target * pointsPerSecond, y: size.height - 4)
                    var arc = Path()
                    arc.move(to: from)
                    arc.addQuadCurve(
                        to: to,
                        control: CGPoint(x: (from.x + to.x) / 2, y: size.height - 26)
                    )
                    context.stroke(arc, with: .color(.yellow.opacity(0.7)), lineWidth: 1.5)
                    var head = Path()
                    head.addEllipse(in: CGRect(x: to.x - 3, y: to.y - 3, width: 6, height: 6))
                    context.fill(head, with: .color(.yellow))
                }
            }
            .frame(width: width, height: 44)

            ForEach(draft.markers) { marker in
                MarkerFlag(
                    marker: marker,
                    pointsPerSecond: pointsPerSecond,
                    isSelected: selection == .marker(marker.id),
                    onSelect: { selection = .marker(marker.id) },
                    onMove: { time in
                        if let index = draft.markers.firstIndex(where: { $0.id == marker.id }) {
                            draft.markers[index].time = TimelineMath.snap(time)
                        }
                    }
                )
            }
        }
        .frame(width: width, height: 44, alignment: .topLeading)
    }
}

private struct MarkerFlag: View {
    let marker: MarkerDoc
    let pointsPerSecond: Double
    let isSelected: Bool
    let onSelect: () -> Void
    let onMove: (Double) -> Void
    @State private var drag: CGFloat = 0

    var body: some View {
        HStack(spacing: 3) {
            Image(systemName: icon)
            Text(marker.name.isEmpty ? marker.action.kind.label : marker.name)
                .lineLimit(1)
        }
        .font(.caption.weight(.semibold))
        .padding(.horizontal, 5)
        .padding(.vertical, 2)
        .background(
            (isSelected ? Color.yellow : Color.yellow.opacity(0.6)),
            in: RoundedRectangle(cornerRadius: 4)
        )
        .foregroundStyle(.black)
        .offset(x: CGFloat(marker.time * pointsPerSecond) + drag, y: 2)
        .gesture(
            DragGesture(minimumDistance: 2)
                .onChanged { drag = $0.translation.width }
                .onEnded { value in
                    onMove(marker.time + Double(value.translation.width) / pointsPerSecond)
                    drag = 0
                }
        )
        .simultaneousGesture(TapGesture().onEnded(onSelect))
        .help("Drag to move; click to edit")
    }

    private var icon: String {
        switch marker.action.kind {
        case .jump: return "arrow.uturn.right"
        case .loop: return "repeat"
        case .pause: return "pause.fill"
        case .stop: return "stop.fill"
        case .fadeOut: return "speaker.wave.1"
        case .fire: return "bolt.fill"
        case .stopPad: return "stop.circle"
        case .volume: return "slider.horizontal.3"
        }
    }
}

private struct ClipLane: View {
    let clip: ClipDoc
    let length: Double
    let fileDuration: Double?
    let waveform: [Float]?
    let width: CGFloat
    let pointsPerSecond: Double
    let isSelected: Bool
    let onSelect: () -> Void
    let onMove: (Double) -> Void
    @State private var drag: CGFloat = 0

    var body: some View {
        ZStack(alignment: .topLeading) {
            Color.clear.frame(width: width, height: 72)
            ClipBox(
                clip: clip,
                length: length,
                fileDuration: fileDuration,
                waveform: waveform,
                isSelected: isSelected
            )
            .frame(width: max(CGFloat(length * pointsPerSecond), 6), height: 62)
            .offset(x: CGFloat(clip.start * pointsPerSecond) + drag, y: 5)
            .gesture(
                DragGesture(minimumDistance: 2)
                    .onChanged { drag = $0.translation.width }
                    .onEnded { value in
                        onMove(clip.start + Double(value.translation.width) / pointsPerSecond)
                        drag = 0
                    }
            )
            .simultaneousGesture(TapGesture().onEnded(onSelect))
        }
        .frame(width: width, height: 72, alignment: .topLeading)
    }
}

private struct ClipBox: View {
    let clip: ClipDoc
    let length: Double
    let fileDuration: Double?
    let waveform: [Float]?
    let isSelected: Bool

    var body: some View {
        ZStack(alignment: .topLeading) {
            RoundedRectangle(cornerRadius: 6)
                .fill(Color.accentColor.opacity(isSelected ? 0.55 : 0.35))
            WaveformShape(clip: clip, length: length, fileDuration: fileDuration, peaks: waveform)
            FadeShape(clip: clip, length: length)
            Text(clip.fileName)
                .font(.caption.weight(.semibold))
                .lineLimit(1)
                .padding(4)
        }
        .overlay(
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(isSelected ? Color.white : Color.clear, lineWidth: 2)
        )
        .clipShape(RoundedRectangle(cornerRadius: 6))
    }
}

/// Draws the part of the file's waveform the clip plays.
private struct WaveformShape: View {
    let clip: ClipDoc
    let length: Double
    let fileDuration: Double?
    let peaks: [Float]?

    var body: some View {
        Canvas { context, size in
            guard let peaks, let duration = fileDuration, duration > 0, length > 0 else { return }
            let buckets = peaks.count / 2
            guard buckets > 0, size.width > 0 else { return }
            let mid = size.height / 2
            let scale = size.height / 2 * 0.9 * CGFloat(clip.gain)
            var path = Path()
            var x: CGFloat = 0
            while x < size.width {
                let t = clip.offset + Double(x / size.width) * length
                let bucket = min(max(Int(t / duration * Double(buckets)), 0), buckets - 1)
                let lo = CGFloat(peaks[bucket * 2])
                let hi = CGFloat(peaks[bucket * 2 + 1])
                path.move(to: CGPoint(x: x, y: mid - hi * scale))
                path.addLine(to: CGPoint(x: x, y: mid - lo * scale + 0.5))
                x += 1
            }
            context.stroke(path, with: .color(.white.opacity(0.8)), lineWidth: 1)
        }
    }
}

/// Shades the fade-in and fade-out regions.
private struct FadeShape: View {
    let clip: ClipDoc
    let length: Double

    var body: some View {
        Canvas { context, size in
            guard length > 0 else { return }
            let pps = size.width / CGFloat(length)
            if clip.fadeIn > 0 {
                var p = Path()
                p.move(to: .zero)
                p.addLine(to: CGPoint(x: CGFloat(clip.fadeIn) * pps, y: 0))
                p.addLine(to: CGPoint(x: 0, y: size.height))
                p.closeSubpath()
                context.fill(p, with: .color(.black.opacity(0.35)))
            }
            if clip.fadeOut > 0 {
                var p = Path()
                p.move(to: CGPoint(x: size.width, y: 0))
                p.addLine(to: CGPoint(x: size.width - CGFloat(clip.fadeOut) * pps, y: 0))
                p.addLine(to: CGPoint(x: size.width, y: size.height))
                p.closeSubpath()
                context.fill(p, with: .color(.black.opacity(0.35)))
            }
        }
        .allowsHitTesting(false)
    }
}

// MARK: - Inspector

private struct InspectorView: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    @Binding var selection: EditorSelection?

    var body: some View {
        Group {
            switch selection {
            case .some(.clip(let index)) where draft.clips.indices.contains(index):
                ClipInspector(draft: $draft, index: index, onRemove: {
                    draft.clips.remove(at: index)
                    selection = nil
                })
            case .some(.marker(let id)) where draft.markers.contains(where: { $0.id == id }):
                MarkerInspector(draft: $draft, id: id, onRemove: {
                    draft.markers.removeAll { $0.id == id }
                    selection = nil
                })
            default:
                Text("Select a clip or marker to edit it. Click the ruler to move the cursor; drag clips and markers to move them.")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .padding(.vertical, 10)
    }
}

/// A number field in seconds.
private struct SecondsField: View {
    let label: String
    @Binding var value: Double

    var body: some View {
        HStack(spacing: 4) {
            Text(label)
            TextField("", value: $value, format: .number.precision(.fractionLength(0...3)))
                .textFieldStyle(.roundedBorder)
                .frame(width: 80)
            Text("s").foregroundStyle(.secondary)
        }
    }
}

private struct ClipInspector: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    let index: Int
    let onRemove: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label(draft.clips[index].fileName, systemImage: "waveform")
                    .font(.headline)
                if let duration = model.durations[draft.clips[index].file] {
                    Text("(\(formatTime(duration)) file)")
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Remove Clip", role: .destructive, action: onRemove)
            }
            HStack(spacing: 18) {
                SecondsField(label: "Start", value: field(\.start, 0))
                SecondsField(label: "Skip into file", value: field(\.offset, 0))
                Toggle("Play to end", isOn: toEnd)
                if !toEnd.wrappedValue {
                    SecondsField(label: "Length", value: length)
                }
            }
            HStack(spacing: 18) {
                SecondsField(label: "Fade in", value: field(\.fadeIn, 0))
                SecondsField(label: "Fade out", value: field(\.fadeOut, 0))
                Picker("Curve", selection: field(\.fadeCurve, .linear)) {
                    ForEach(CurveDoc.allCases, id: \.self) { curve in
                        Text(curve.label).tag(curve)
                    }
                }
                .frame(width: 180)
                HStack(spacing: 6) {
                    Text("Clip volume")
                    Slider(value: clipGain, in: 0...2).frame(width: 100)
                }
            }
            if let info = model.soundInfos[draft.clips[index].file] {
                HStack(spacing: 18) {
                    Label(loudnessText(info), systemImage: "speaker.wave.2")
                        .font(.callout.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .help("Loudness (EBU R128) and peak of the file, and what level matching does to it")
                    Button("Trim Silence") { trimSilence(info) }
                        .disabled(!hasSilence(info))
                        .help("Start where the sound starts and end where it ends, so the pad fires instantly")
                    if hasSilence(info) {
                        Text(silenceText(info))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
    }

    private func loudnessText(_ info: SoundInfo) -> String {
        guard let loudness = info.loudness else { return "Silent" }
        var text = String(format: "%.1f LUFS", loudness)
        if let peak = info.peakDb {
            text += String(format: ", peak %.1f dBFS", peak)
        }
        if draft.levelMatch, let gain = info.levelGainDb {
            text += String(format: " → plays %+.1f dB", gain)
        }
        return text
    }

    /// Leading or trailing silence worth trimming that is still in the clip.
    private func hasSilence(_ info: SoundInfo) -> Bool {
        guard draft.clips.indices.contains(index) else { return false }
        let clip = draft.clips[index]
        let lead = info.leadSilence - clip.offset > AppModel.minimumTrimSeconds
        let soundEnd = info.duration - info.tailSilence
        let clipEnd = clip.length.map { clip.offset + $0 } ?? info.duration
        let tail = clipEnd - soundEnd > 0.05
        return lead || tail
    }

    private func silenceText(_ info: SoundInfo) -> String {
        var parts: [String] = []
        if info.leadSilence >= AppModel.minimumTrimSeconds {
            parts.append(String(format: "%.2f s silent at the start", info.leadSilence))
        }
        if info.tailSilence > 0.05 {
            parts.append(String(format: "%.2f s at the end", info.tailSilence))
        }
        return parts.joined(separator: ", ")
    }

    private func trimSilence(_ info: SoundInfo) {
        guard draft.clips.indices.contains(index) else { return }
        let clip = draft.clips[index]
        // Never extend a clip the operator already shortened.
        let clipEnd = clip.length.map { clip.offset + $0 } ?? info.duration
        let start = max(info.leadSilence, clip.offset)
        let end = min(clipEnd, info.duration - info.tailSilence)
        guard end - start > 0.01 else { return }
        draft.clips[index].offset = start
        draft.clips[index].length = end - start
    }

    private func field<T>(_ keyPath: WritableKeyPath<ClipDoc, T>, _ fallback: T) -> Binding<T> {
        Binding(
            get: { draft.clips.indices.contains(index) ? draft.clips[index][keyPath: keyPath] : fallback },
            set: { if draft.clips.indices.contains(index) { draft.clips[index][keyPath: keyPath] = $0 } }
        )
    }

    private var toEnd: Binding<Bool> {
        Binding(
            get: { draft.clips.indices.contains(index) && draft.clips[index].length == nil },
            set: { playToEnd in
                guard draft.clips.indices.contains(index) else { return }
                if playToEnd {
                    draft.clips[index].length = nil
                } else {
                    let clip = draft.clips[index]
                    draft.clips[index].length = TimelineMath.length(of: clip, durations: model.durations)
                }
            }
        )
    }

    private var length: Binding<Double> {
        Binding(
            get: { draft.clips.indices.contains(index) ? (draft.clips[index].length ?? 0) : 0 },
            set: { if draft.clips.indices.contains(index) { draft.clips[index].length = max($0, 0) } }
        )
    }

    private var clipGain: Binding<Double> {
        Binding(
            get: { draft.clips.indices.contains(index) ? Double(draft.clips[index].gain) : 1 },
            set: { if draft.clips.indices.contains(index) { draft.clips[index].gain = Float($0) } }
        )
    }
}

private struct MarkerInspector: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    let id: UInt64
    let onRemove: () -> Void

    private var index: Int? { draft.markers.firstIndex { $0.id == id } }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 18) {
                Image(systemName: "flag.fill").foregroundStyle(.yellow)
                TextField("Name", text: field(\.name, ""))
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 180)
                SecondsField(label: "At", value: field(\.time, 0))
                Picker("Action", selection: kind) {
                    ForEach(ActionKind.allCases, id: \.self) { kind in
                        Text(kind.label).tag(kind)
                    }
                }
                .frame(width: 180)
                Spacer()
                Button("Remove Marker", role: .destructive, action: onRemove)
            }
            actionDetails
            Text(explanation)
                .font(.callout)
                .foregroundStyle(.secondary)
        }
    }

    @ViewBuilder
    private var actionDetails: some View {
        switch kind.wrappedValue {
        case .jump, .loop:
            HStack(spacing: 18) {
                Picker("Go to", selection: targetChoice) {
                    Text("A time").tag(UInt64(0))
                    ForEach(draft.markers.filter { $0.id != id }) { other in
                        Text("Marker \"\(other.name)\"").tag(other.id)
                    }
                }
                .frame(width: 240)
                if targetChoice.wrappedValue == 0 {
                    SecondsField(label: "Time", value: targetTime)
                }
                if kind.wrappedValue == .loop {
                    Picker("Repeat", selection: loopMode) {
                        Text("A number of times").tag(LoopMode.times)
                        Text("Until the pad is pressed (vamp)").tag(LoopMode.vamp)
                        Text("Forever").tag(LoopMode.forever)
                    }
                    .frame(width: 300)
                    if loopMode.wrappedValue == .times {
                        Stepper("\(count.wrappedValue)×", value: count, in: 1...999)
                    }
                }
            }
        case .fadeOut:
            SecondsField(label: "Fade length", value: fadeSeconds)
        case .fire, .stopPad:
            HStack(spacing: 18) {
                Picker("Pad", selection: actionField(\.pad, nil)) {
                    Text("Choose a pad…").tag(Int?.none)
                    ForEach(otherPads, id: \.slot) { cue in
                        Text(padLabel(cue)).tag(Int?.some(cue.slot))
                    }
                }
                .frame(width: 320)
                if kind.wrappedValue == .stopPad {
                    Toggle("Use the pad's own fade-out", isOn: usePadFade)
                    if !usePadFade.wrappedValue {
                        SecondsField(label: "Fade", value: stopSeconds)
                    }
                }
                if let note = padNote {
                    Label(note, systemImage: "info.circle")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
            }
        case .volume:
            HStack(spacing: 18) {
                Text("Level")
                Slider(value: db, in: -40...6, step: 1)
                    .frame(width: 200)
                Text(db.wrappedValue <= -40 ? "Silent" : String(format: "%+.0f dB", db.wrappedValue))
                    .monospacedDigit()
                    .frame(width: 60, alignment: .leading)
                SecondsField(label: "Over", value: volumeSeconds)
            }
        case .pause, .stop:
            EmptyView()
        }
    }

    /// Pads a marker can act on: every other assigned pad.
    private var otherPads: [CueDoc] {
        model.show.cues.filter { $0.slot != draft.slot }.sorted { $0.slot < $1.slot }
    }

    private func padLabel(_ cue: CueDoc) -> String {
        let slots = max(model.show.slots, 1)
        let title = cue.title.isEmpty ? "Pad \(cue.slot % slots + 1)" : cue.title
        guard model.show.banks.count > 1 else { return title }
        let bank = cue.slot / slots
        let name = model.show.banks.indices.contains(bank) ? model.show.banks[bank] : "Bank \(bank + 1)"
        return "\(name) · \(title)"
    }

    /// Says when the chosen pad cannot be hit at the exact sample.
    private var padNote: String? {
        guard let slot = actionField(\.pad, nil).wrappedValue, let target = model.show.cue(at: slot) else {
            return nil
        }
        if target.playlist != nil { return "Playlist: acts within about 30 ms" }
        if target.output != draft.output { return "Another output: acts within about 30 ms" }
        return "Same output: sample-exact"
    }

    private var usePadFade: Binding<Bool> {
        Binding(
            get: { actionField(\.seconds, nil).wrappedValue == nil },
            set: { actionField(\.seconds, nil).wrappedValue = $0 ? nil : 0.5 }
        )
    }

    private var stopSeconds: Binding<Double> {
        Binding(
            get: { actionField(\.seconds, nil).wrappedValue ?? 0.5 },
            set: { actionField(\.seconds, nil).wrappedValue = max($0, 0) }
        )
    }

    private var db: Binding<Double> {
        Binding(
            get: { actionField(\.db, nil).wrappedValue ?? 0 },
            set: { actionField(\.db, nil).wrappedValue = $0 <= -40 ? -96 : $0 }
        )
    }

    private var volumeSeconds: Binding<Double> {
        Binding(
            get: { actionField(\.seconds, nil).wrappedValue ?? 0 },
            set: { actionField(\.seconds, nil).wrappedValue = max($0, 0) }
        )
    }

    private var explanation: String {
        switch kind.wrappedValue {
        case .jump: return "When the playhead reaches this marker, it jumps to the target and keeps playing."
        case .loop:
            switch loopMode.wrappedValue {
            case .times: return "Jumps back to the target, then continues past this marker once the repeats are used up."
            case .vamp: return "Vamp: loops until the pad is pressed again (or its key, MIDI or OSC), then plays on past this marker. Put the marker at the end of a bar for a musical exit."
            case .forever: return "Loops until you stop the pad."
            }
        case .pause: return "Playback pauses here. Play from the editor or fire the pad to restart."
        case .stop: return "Playback stops here and returns to the start."
        case .fadeOut: return "Everything on this pad fades to silence, then stops."
        case .fire: return "Fires the chosen pad at this point, as if it were pressed (with its fade-in, group and ducking; a vamping pad goes). Use it to stack a horn on a beat or chain sounds."
        case .stopPad: return "Stops the chosen pad at this point, e.g. ending a crowd loop when the song kicks in."
        case .volume: return "Changes this pad's volume from here, e.g. down under an announcement, then add another Volume marker at 0 dB to bring it back. Each press starts at full volume."
        }
    }

    // Bindings that tolerate the marker disappearing.

    private func field<T>(_ keyPath: WritableKeyPath<MarkerDoc, T>, _ fallback: T) -> Binding<T> {
        Binding(
            get: { index.map { draft.markers[$0][keyPath: keyPath] } ?? fallback },
            set: { value in if let i = index { draft.markers[i][keyPath: keyPath] = value } }
        )
    }

    private func actionField<T>(_ keyPath: WritableKeyPath<ActionDoc, T>, _ fallback: T) -> Binding<T> {
        Binding(
            get: { index.map { draft.markers[$0].action[keyPath: keyPath] } ?? fallback },
            set: { value in if let i = index { draft.markers[i].action[keyPath: keyPath] = value } }
        )
    }

    private var kind: Binding<ActionKind> {
        Binding(
            get: { index.map { draft.markers[$0].action.kind } ?? .stop },
            set: { kind in
                guard let i = index else { return }
                draft.markers[i].action.kind = kind
                if kind.needsTarget, draft.markers[i].action.to == nil {
                    draft.markers[i].action.to = TargetDoc(time: 0, marker: nil)
                }
                if kind == .fadeOut, draft.markers[i].action.seconds == nil {
                    draft.markers[i].action.seconds = 2
                }
                // Clear fields the new kind does not use, so the file stays tidy.
                if !kind.needsPad { draft.markers[i].action.pad = nil }
                if kind == .volume {
                    draft.markers[i].action.db = draft.markers[i].action.db ?? -12
                    draft.markers[i].action.seconds = draft.markers[i].action.seconds ?? 0.5
                } else {
                    draft.markers[i].action.db = nil
                }
                if kind == .fire { draft.markers[i].action.seconds = nil }
            }
        )
    }

    /// 0 = a time; otherwise a marker id.
    private var targetChoice: Binding<UInt64> {
        Binding(
            get: { actionField(\.to, nil).wrappedValue?.marker ?? 0 },
            set: { choice in
                actionField(\.to, nil).wrappedValue = choice == 0
                    ? TargetDoc(time: 0, marker: nil)
                    : TargetDoc(time: nil, marker: choice)
            }
        )
    }

    private var targetTime: Binding<Double> {
        Binding(
            get: { actionField(\.to, nil).wrappedValue?.time ?? 0 },
            set: { actionField(\.to, nil).wrappedValue = TargetDoc(time: max($0, 0), marker: nil) }
        )
    }

    private enum LoopMode: Hashable {
        case times, vamp, forever
    }

    private var loopMode: Binding<LoopMode> {
        Binding(
            get: {
                if actionField(\.hold, nil).wrappedValue == true { return .vamp }
                return actionField(\.count, nil).wrappedValue == nil ? .forever : .times
            },
            set: { mode in
                switch mode {
                case .times:
                    actionField(\.hold, nil).wrappedValue = nil
                    if actionField(\.count, nil).wrappedValue == nil {
                        actionField(\.count, nil).wrappedValue = 1
                    }
                case .vamp:
                    actionField(\.hold, nil).wrappedValue = true
                    actionField(\.count, nil).wrappedValue = nil
                case .forever:
                    actionField(\.hold, nil).wrappedValue = nil
                    actionField(\.count, nil).wrappedValue = nil
                }
            }
        )
    }

    private var count: Binding<Int> {
        Binding(
            get: { Int(actionField(\.count, nil).wrappedValue ?? 1) },
            set: { actionField(\.count, nil).wrappedValue = UInt32(clamping: $0) }
        )
    }

    private var fadeSeconds: Binding<Double> {
        Binding(
            get: { actionField(\.seconds, nil).wrappedValue ?? 2 },
            set: { actionField(\.seconds, nil).wrappedValue = max($0, 0) }
        )
    }
}

/// The pad's MIDI trigger, with Learn (live, applies immediately) and
/// Clear (part of the draft).
private struct MidiField: View {
    @EnvironmentObject private var model: AppModel
    @Binding var trigger: MidiTrigger?
    let slot: Int

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "pianokeys")
            if model.learningTarget == "cue:\(slot)" {
                Text("Press a MIDI control…").foregroundStyle(.orange)
                Button("Cancel") { model.cancelLearn() }
            } else {
                Text(trigger?.label ?? "No MIDI")
                    .foregroundStyle(trigger == nil ? Color.secondary : Color.primary)
                Button("Learn") { model.learnMIDI("cue:\(slot)") }
                    .help("Press a MIDI key or pad to fire this pad with it")
                if trigger != nil {
                    Button("Clear") { trigger = nil }
                }
            }
        }
        // A learn completes on the engine side; pick up the result.
        .onChange(of: model.show.cue(at: slot)?.midi) { _, learned in
            if let learned { trigger = learned }
        }
    }
}

/// How the pad behaves when fired: exclusive group, ducking, what a second
/// press does, and which output channels it uses.
private struct PlaybackRow: View {
    @Binding var draft: CueDoc
    let channels: Int

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 20) {
                behaviour
                Spacer()
            }
            HStack(spacing: 20) {
                timing
                Spacer()
            }
        }
    }

    @ViewBuilder
    private var behaviour: some View {
            HStack(spacing: 6) {
                Text("Group").fixedSize()
                TextField("none", text: group)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 110)
            }
            .help("Pads in the same group (e.g. \"Music\") fade each other out")

            HStack(spacing: 6) {
                Toggle("Duck others", isOn: ducking)
                    .fixedSize()
                if ducking.wrappedValue {
                    Slider(value: duckDB, in: -40 ... -3)
                        .frame(width: 100)
                    Text(String(format: "%.0f dB", duckDB.wrappedValue))
                        .font(.caption.monospacedDigit())
                        .frame(width: 44, alignment: .leading)
                }
            }
            .help("Lower everything else on this output while this pad plays")

            Picker("Pressed again", selection: $draft.retrigger) {
                ForEach(Retrigger.allCases, id: \.self) { mode in
                    Text(mode.label).tag(mode)
                }
            }
            .frame(width: 210)
            .help("What pressing the pad does while it plays (a vamp always continues)")
    }

    @ViewBuilder
    private var timing: some View {
            HStack(spacing: 4) {
                Text("Fade in").fixedSize()
                TextField("", value: $draft.fadeIn, format: .number.precision(.fractionLength(0...2)))
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 44)
                Text("out").fixedSize()
                TextField("", value: fadeOut, format: .number.precision(.fractionLength(0...2)))
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 44)
                Text("s").foregroundStyle(.secondary)
            }
            .help("Fade in each time the pad fires; fade-out length for Fade Out and \"pressed again: fade\"")

            Picker("Channels", selection: route) {
                Text("All").tag("")
                ForEach(routeOptions, id: \.self) { option in
                    Text(option.label).tag("\(option.first):\(option.count)")
                }
                if let current = draft.route, !routeOptions.contains(current) {
                    Text("\(current.label) (not on device)").tag("\(current.first):\(current.count)")
                }
            }
            .frame(width: 200)
            ActionsButton(draft: $draft)
    }

    /// Stereo pairs, then single channels.
    private var routeOptions: [RouteDoc] {
        let pairs = stride(from: 1, to: channels, by: 2).map { RouteDoc(first: $0, count: 2) }
        let singles = (1...max(channels, 1)).map { RouteDoc(first: $0, count: 1) }
        return pairs + singles
    }

    private var fadeOut: Binding<Double> {
        Binding(
            get: { draft.fadeOutSeconds },
            set: { draft.fadeOut = max($0, 0) }
        )
    }

    private var group: Binding<String> {
        Binding(
            get: { draft.group ?? "" },
            set: { draft.group = $0.trimmingCharacters(in: .whitespaces).isEmpty ? nil : $0 }
        )
    }

    private var ducking: Binding<Bool> {
        Binding(
            get: { draft.duck != nil },
            set: { draft.duck = $0 ? -12 : nil }
        )
    }

    private var duckDB: Binding<Double> {
        Binding(
            get: { Double(draft.duck ?? -12) },
            set: { draft.duck = Float($0.rounded()) }
        )
    }

    private var route: Binding<String> {
        Binding(
            get: { draft.route.map { "\($0.first):\($0.count)" } ?? "" },
            set: { tag in
                let parts = tag.split(separator: ":").compactMap { Int($0) }
                draft.route = parts.count == 2 ? RouteDoc(first: parts[0], count: parts[1]) : nil
            }
        )
    }
}

/// A playlist pad's songs: order (drag to reorder), shuffle,
/// auto-advance and crossfade.
private struct PlaylistEditor: View {
    @Binding var draft: CueDoc
    let currentItem: Int?
    let onPlay: () -> Void
    let onSkip: () -> Void
    let onStop: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 14) {
                Button(action: addSongs) { Label("Add Songs…", systemImage: "music.note.list") }
                Toggle("Shuffle", isOn: field(\.shuffle, false))
                Toggle("Play on into the next song", isOn: field(\.autoAdvance, true))
                HStack(spacing: 4) {
                    Text("Crossfade")
                    TextField("", value: field(\.crossfade, 2), format: .number.precision(.fractionLength(0...1)))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 44)
                    Text("s").foregroundStyle(.secondary)
                }
                Spacer()
                Button(action: onPlay) { Image(systemName: "play.fill") }
                    .help("Play")
                Button(action: onSkip) { Image(systemName: "forward.end.fill") }
                    .help("Next song")
                Button(action: onStop) { Image(systemName: "stop.fill") }
            }
            .padding(.horizontal, 16)
            .padding(.top, 8)

            List {
                ForEach(Array(items.enumerated()), id: \.offset) { index, file in
                    HStack {
                        Text("\(index + 1)")
                            .font(.callout.monospacedDigit())
                            .foregroundStyle(.secondary)
                            .frame(width: 28, alignment: .trailing)
                        Image(systemName: currentItem == index ? "speaker.wave.2.fill" : "music.note")
                            .foregroundStyle(currentItem == index ? Color.green : Color.secondary)
                        Text(URL(fileURLWithPath: file).deletingPathExtension().lastPathComponent)
                        Spacer()
                        Button(role: .destructive) {
                            remove(at: index)
                        } label: {
                            Image(systemName: "minus.circle")
                        }
                        .buttonStyle(.borderless)
                        .help("Remove from the playlist")
                    }
                }
                .onMove(perform: move)
            }
            Text("Each press plays the next song; pressing while it plays crossfades to the next (or set \"Pressed again\" to stop or fade). Right-click the pad for Next Song.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 16)
                .padding(.bottom, 8)
        }
    }

    private var items: [String] { draft.playlist?.items ?? [] }

    private func field<T>(_ keyPath: WritableKeyPath<PlaylistDoc, T>, _ fallback: T) -> Binding<T> {
        Binding(
            get: { draft.playlist?[keyPath: keyPath] ?? fallback },
            set: { value in draft.playlist?[keyPath: keyPath] = value }
        )
    }

    private func addSongs() {
        let panel = NSOpenPanel()
        panel.title = "Add songs"
        panel.allowedContentTypes = [.audio]
        panel.allowsMultipleSelection = true
        guard panel.runModal() == .OK else { return }
        draft.playlist?.items.append(contentsOf: panel.urls.map(\.path))
    }

    private func remove(at index: Int) {
        guard draft.playlist?.items.indices.contains(index) == true else { return }
        draft.playlist?.items.remove(at: index)
    }

    private func move(from source: IndexSet, to destination: Int) {
        draft.playlist?.items.move(fromOffsets: source, toOffset: destination)
    }
}

/// The pad's picture: a thumbnail, with Choose / Remove.
private struct PictureButton: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc

    var body: some View {
        Menu {
            Button("Choose Picture…", action: choose)
            if draft.image != nil {
                Button("Remove Picture") { draft.image = nil }
            }
        } label: {
            if let image = model.padImage(for: draft) {
                Image(nsImage: image)
                    .resizable()
                    .scaledToFill()
                    .frame(width: 22, height: 22)
                    .clipShape(RoundedRectangle(cornerRadius: 4))
            } else {
                Label("Picture", systemImage: "photo")
            }
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .help("A picture shown on the pad (or drop an image on the pad)")
    }

    private func choose() {
        let panel = NSOpenPanel()
        panel.title = "Choose a picture for the pad"
        panel.allowedContentTypes = [.image]
        if panel.runModal() == .OK, let url = panel.url {
            draft.image = model.storedImagePath(for: url)
        }
    }
}

// MARK: - Pad actions

/// "Actions…": the pad's play mode and what it does when it starts.
private struct ActionsButton: View {
    @Binding var draft: CueDoc
    @State private var showing = false

    var body: some View {
        Button {
            showing = true
        } label: {
            Label(title, systemImage: draft.hasActions ? "bolt.fill" : "bolt")
        }
        .help("Play mode, and actions run when the pad starts (stop others, fire a pad, duck, switch bank)")
        .popover(isPresented: $showing, arrowEdge: .bottom) {
            ActionsEditor(draft: $draft)
        }
    }

    private var title: String {
        let count = draft.onFire.count + (draft.playMode == .bank ? 0 : 1)
        return count == 0 ? "Actions…" : "Actions (\(count))…"
    }
}

private struct ActionsEditor: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Pad Actions").font(.headline)
            Picker("Play mode", selection: $draft.playMode) {
                ForEach(PlayMode.allCases, id: \.self) { mode in
                    Text(mode.label).tag(mode)
                }
            }
            .frame(width: 420)
            Divider()
            Text("When this pad starts").font(.subheadline.weight(.semibold))
            if draft.onFire.isEmpty {
                Text("Nothing else happens.")
                    .foregroundStyle(.secondary)
            }
            ForEach($draft.onFire) { $action in
                ActionRow(action: $action, slot: draft.slot) {
                    draft.onFire.removeAll { $0.id == action.id }
                }
            }
            Menu("Add Action") {
                ForEach(FireActionKind.allCases, id: \.self) { kind in
                    Button(kind.label) { draft.onFire.append(FireAction(kind: kind)) }
                }
            }
            .fixedSize()
            Text("Actions run in order each time the pad starts, however it's fired (key, click, MIDI, OSC, remote, rundown, marker). Pads with actions show ⚡.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(16)
        .frame(width: 600)
    }
}

private struct ActionRow: View {
    @EnvironmentObject private var model: AppModel
    @Binding var action: FireAction
    let slot: Int
    let onRemove: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Text(action.kind.label)
                .frame(width: 150, alignment: .leading)
            switch action.kind {
            case .stopOthers:
                Toggle("This bank only", isOn: thisBank)
                seconds("Fade", fallback: 1)
            case .firePad:
                padPicker
                seconds("After", fallback: 0)
            case .stopPad:
                padPicker
                Toggle("Its own fade", isOn: ownFade)
                if !ownFade.wrappedValue {
                    seconds("Fade", fallback: 0.5)
                }
            case .duck:
                Text("by")
                TextField("", value: db, format: .number.precision(.fractionLength(0)))
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 44)
                Text("dB")
                seconds("for", fallback: 5)
            case .bank:
                Picker("Bank", selection: bank) {
                    ForEach(Array(model.show.banks.enumerated()), id: \.offset) { index, name in
                        Text(name).tag(index)
                    }
                }
                .labelsHidden()
                .frame(width: 160)
            }
            Spacer(minLength: 0)
            Button(role: .destructive, action: onRemove) {
                Image(systemName: "minus.circle.fill")
            }
            .buttonStyle(.borderless)
            .help("Remove this action")
        }
    }

    private var padPicker: some View {
        Picker("Pad", selection: $action.pad) {
            Text("Choose a pad…").tag(Int?.none)
            ForEach(model.show.cues.filter { $0.slot != slot }.sorted { $0.slot < $1.slot }, id: \.slot) { cue in
                Text(padLabel(cue)).tag(Int?.some(cue.slot))
            }
        }
        .labelsHidden()
        .frame(width: 200)
    }

    private func padLabel(_ cue: CueDoc) -> String {
        let slots = max(model.show.slots, 1)
        let title = cue.title.isEmpty ? "Pad \(cue.slot % slots + 1)" : cue.title
        guard model.show.banks.count > 1 else { return title }
        let bankIndex = cue.slot / slots
        let name = model.show.banks.indices.contains(bankIndex) ? model.show.banks[bankIndex] : "Bank \(bankIndex + 1)"
        return "\(name) · \(title)"
    }

    private func seconds(_ label: String, fallback value: Double) -> some View {
        HStack(spacing: 4) {
            Text(label)
            TextField("", value: Binding(
                get: { action.seconds ?? value },
                set: { action.seconds = max($0, 0) }
            ), format: .number.precision(.fractionLength(0...2)))
            .textFieldStyle(.roundedBorder)
            .frame(width: 50)
            Text("s").foregroundStyle(.secondary)
        }
    }

    private var thisBank: Binding<Bool> {
        Binding(get: { action.thisBank ?? false }, set: { action.thisBank = $0 ? true : nil })
    }

    private var ownFade: Binding<Bool> {
        Binding(get: { action.seconds == nil }, set: { action.seconds = $0 ? nil : 0.5 })
    }

    private var db: Binding<Double> {
        Binding(get: { action.db ?? -12 }, set: { action.db = min(max($0, -60), 0) })
    }

    private var bank: Binding<Int> {
        Binding(get: { action.bank ?? 0 }, set: { action.bank = $0 })
    }
}

// MARK: - Colour

/// The pad's colour: presets, and every colour already used in the show
/// (so another pad's exact colour is one click, no eyedropper needed).
private struct ColourMenu: View {
    @EnvironmentObject private var model: AppModel
    @Binding var draft: CueDoc
    @State private var managing = false

    private struct UsedColour: Hashable {
        var value: String
        var pads: [String]
    }

    var body: some View {
        Menu {
            if !model.show.colors.isEmpty {
                Section("Show colours") {
                    ForEach(model.show.colors, id: \.self) { preset in
                        Button {
                            draft.color = preset.value
                        } label: {
                            Label {
                                Text(preset.name)
                            } icon: {
                                Image(nsImage: PadColor.swatch(PadColor.color(named: preset.value)))
                            }
                        }
                    }
                }
            }
            Section("Standard") {
                ForEach(PadColor.allCases, id: \.self) { preset in
                    Button {
                        draft.color = preset.rawValue
                    } label: {
                        Label {
                            Text(preset.rawValue.capitalized)
                        } icon: {
                            Image(nsImage: PadColor.swatch(preset.color))
                        }
                    }
                }
            }
            if !used.isEmpty {
                Section("Used in this show") {
                    ForEach(used, id: \.value) { entry in
                        Button {
                            draft.color = entry.value
                        } label: {
                            Label {
                                Text(describe(entry))
                            } icon: {
                                Image(nsImage: PadColor.swatch(PadColor.color(named: entry.value)))
                            }
                        }
                    }
                }
            }
            Divider()
            Button("Save This Colour as a Preset…") {
                model.saveColourPreset(PadColor.hex(PadColor.color(named: current)) ?? current)
            }
            Button("Manage Colour Presets…") { managing = true }
        } label: {
            HStack(spacing: 6) {
                Image(nsImage: PadColor.swatch(PadColor.color(named: current)))
                Text(name(of: current))
            }
        }
        .fixedSize()
        .help("Pick a show colour, a standard colour, or one another pad already uses; the colour well next to it picks any colour")
        .sheet(isPresented: $managing) {
            ColourPresetsView()
                .environmentObject(model)
        }
    }

    private var current: String { draft.color ?? PadColor.blue.rawValue }

    /// Custom colours other pads use, most used first.
    private var used: [UsedColour] {
        var byColour: [String: [String]] = [:]
        for cue in model.show.cues where cue.slot != draft.slot {
            guard let value = cue.color, PadColor(rawValue: value) == nil,
                  model.show.preset(for: value) == nil else { continue }
            let title = cue.title.isEmpty ? "Pad \(cue.slot + 1)" : cue.title
            byColour[value.uppercased(), default: []].append(title)
        }
        return byColour
            .map { UsedColour(value: $0.key, pads: $0.value) }
            .sorted { ($0.pads.count, $1.value) > ($1.pads.count, $0.value) }
    }

    private func describe(_ entry: UsedColour) -> String {
        let shown = entry.pads.prefix(2).joined(separator: ", ")
        let more = entry.pads.count > 2 ? " +\(entry.pads.count - 2)" : ""
        return "\(shown)\(more)  \(entry.value)"
    }

    private func name(of value: String) -> String {
        if let preset = model.show.preset(for: value) { return preset.name }
        return PadColor(rawValue: value)?.rawValue.capitalized ?? value.uppercased()
    }
}
