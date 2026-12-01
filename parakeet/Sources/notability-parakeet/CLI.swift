import AVFoundation
import FluidAudio
import Foundation

struct Offsets: Encodable {
    let from: UInt64
    let to: UInt64
}
struct Segment: Encodable {
    let offsets: Offsets
    let text: String
}
struct Transcript: Encodable {
    let transcription: [Segment]
}
enum Failure: Error {
    case arguments, format, buffer, missingTimings
}
@main struct CLI {
    static func main() async throws {
        let args = Array(CommandLine.arguments.dropFirst())
        if args == ["--version"] {
            print("notability-parakeet 0.3.0 (Parakeet TDT v3)")
            return
        }
        guard args == ["--prepare"] || args.count == 2 else { throw Failure.arguments }
        let models = try await AsrModels.downloadAndLoad(version: .v3)
        if args == ["--prepare"] { return }
        let manager = AsrManager(config: .default)
        try await manager.loadModels(models)
        let audio = try AVAudioFile(forReading: URL(fileURLWithPath: args[0]),
                                    commonFormat: .pcmFormatFloat32, interleaved: false)
        guard audio.processingFormat.channelCount == 1,
              audio.processingFormat.sampleRate == 16000 else { throw Failure.format }
        let frameLimit: AVAudioFrameCount = 60 * 16000
        guard let buffer = AVAudioPCMBuffer(pcmFormat: audio.processingFormat,
                                            frameCapacity: frameLimit) else { throw Failure.buffer }
        var segments: [Segment] = []
        while audio.framePosition < audio.length {
            let base = Double(audio.framePosition) / 16000
            try audio.read(into: buffer, frameCount: AVAudioFrameCount(min(Int64(frameLimit), audio.length - audio.framePosition)))
            guard buffer.frameLength > 0, let channel = buffer.floatChannelData?[0] else { throw Failure.buffer }
            let samples = Array(UnsafeBufferPointer(start: channel, count: Int(buffer.frameLength)))
            var decoderState = try TdtDecoderState()
            let result = try await manager.transcribe(samples, decoderState: &decoderState)
            let text = result.text.trimmingCharacters(in: .whitespacesAndNewlines)
            if text.isEmpty { continue }
            let duration = Double(buffer.frameLength) / 16000
            // Use observed token timestamps when available, otherwise actual chunk boundaries.
            let first = result.tokenTimings?.first?.startTime ?? 0
            let last = result.tokenTimings?.last?.endTime ?? duration
            let start = min(duration, max(0, first.isFinite ? first : 0))
            let end = min(duration, max(start, last.isFinite ? last : duration))
            segments.append(Segment(offsets: Offsets(from: UInt64((base + start) * 1000),
                                                     to: UInt64((base + end) * 1000)), text: text))
        }
        let data = try JSONEncoder().encode(Transcript(transcription: segments))
        try data.write(to: URL(fileURLWithPath: args[1]), options: .atomic)
    }
}
