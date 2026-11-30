import SwiftUI

/// The pad editor's EQ button: a popover with low, mid and high bands.
/// Changes are heard straight away on a playing pad once the editor is
/// saved; the pad's file is never changed.
struct EqButton: View {
    @Binding var eq: EqDoc?
    @State private var showing = false

    var body: some View {
        Button {
            showing.toggle()
        } label: {
            Label(isOn ? "EQ ●" : "EQ", systemImage: "slider.vertical.3")
        }
        .help(isOn ? summary : "Three-band EQ")
        .popover(isPresented: $showing, arrowEdge: .bottom) {
            EqEditor(eq: $eq)
        }
    }

    private var isOn: Bool { !(eq?.isFlat ?? true) }

    private var summary: String {
        guard let eq else { return "EQ" }
        return String(format: "EQ: low %+.0f dB, mid %+.0f dB at %@, high %+.0f dB",
                      eq.lowDb, eq.midDb, EqEditor.hz(eq.midHz), eq.highDb)
    }
}

struct EqEditor: View {
    @Binding var eq: EqDoc?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("EQ").font(.headline)
            band("Low (120 Hz)", \.lowDb)
            band("Mid", \.midDb)
            HStack {
                Text("Mid frequency").frame(width: 110, alignment: .leading)
                Slider(
                    value: Binding(
                        get: { log10(Double(value.midHz)) },
                        set: { update(\.midHz, Float(pow(10, $0).rounded())) }
                    ),
                    in: log10(200)...log10(5_000)
                )
                .frame(width: 180)
                Text(Self.hz(value.midHz)).monospacedDigit().frame(width: 70, alignment: .leading)
            }
            band("High (8 kHz)", \.highDb)
            HStack {
                Button("Flat") { eq = nil }
                    .disabled(value.isFlat)
                Spacer()
                Text("±24 dB. Plays live; the file isn't changed.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(16)
        .frame(width: 400)
    }

    private var value: EqDoc { eq ?? EqDoc() }

    private func update(_ key: WritableKeyPath<EqDoc, Float>, _ newValue: Float) {
        var copy = value
        copy[keyPath: key] = newValue
        eq = copy.isFlat && copy.midHz == EqDoc().midHz ? nil : copy
    }

    private func band(_ title: String, _ key: WritableKeyPath<EqDoc, Float>) -> some View {
        HStack {
            Text(title).frame(width: 110, alignment: .leading)
            Slider(
                value: Binding(get: { Double(value[keyPath: key]) }, set: { update(key, Float($0.rounded())) }),
                in: -24...24
            )
            .frame(width: 180)
            Text(String(format: "%+.0f dB", value[keyPath: key]))
                .monospacedDigit()
                .frame(width: 70, alignment: .leading)
        }
    }

    static func hz(_ hz: Float) -> String {
        hz >= 1000 ? String(format: "%.1f kHz", hz / 1000) : String(format: "%.0f Hz", hz)
    }
}
