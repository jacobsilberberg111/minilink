// MiniLink Turbo: streams this Mac's screen to MiniLink as low-latency hardware H.264, and applies
// the mouse and keyboard input MiniLink sends back. The same approach as Parsec/RustDesk, instead of
// Apple's Screen Sharing (which gives non-Apple viewers only its slow classic encodings).
//
// It listens on 127.0.0.1 only; MiniLink reaches it through its SSH connection, which provides the
// authentication and encryption. Runs as a LaunchAgent in the logged-in user's session.
//
// Wire format, both directions: [type: u8][length: u32 big-endian][payload].
//   Mac -> PC  0x01 hello   JSON {version, screen, input, width, height}
//              0x03 frame   [flags u8: 1 = keyframe][timestamp µs: u64 BE][H.264 Annex B]
//              0x05 status  JSON {message, code?}
//              0x06 stats   JSON {bitrate, targetBitrate, rttMs, window} about twice a second
//              0x07 cursor  JSON {png, w, h, x, y} the Mac's cursor picture (drawn at 2x; size and hot
//                           spot in points) whenever it changes, while localCursor is on
//   PC -> Mac  0x10 input    JSON {t: move|down|up|scroll|key|release, ...}
//              0x11 keyframe (empty)
//              0x12 settings JSON {fps, bitrate, maxWidth, test?, display?, localCursor?}; starts (or restarts) the
//                            stream. display {width, height, hz, retina} (Turbo Ultra) switches the Mac's
//                            main display to the mode that looks like that size until settings without
//                            it arrive or the viewer leaves. localCursor leaves the cursor out of the
//                            picture and sends its shape instead, for the viewer to draw with no delay.
//                   bitrate is the most the stream may use; it adapts below that to the link.
//                   test: "pattern" or "noise" streams a made-up picture instead of the screen
//                   (needs no permission); "noise" adds a video-sized patch that never compresses.
//              0x13 ack      (empty) the viewer received one frame
//
// Flow control: a round trip's worth of frames plus about 150 ms of slack may be unacknowledged,
// so Wi-Fi's latency spikes don't stall the stream. Past that the Mac skips encoding and sends the
// newest picture once the viewer catches up, so a slow link lowers the frame rate instead of
// building up delay (and never needs a keyframe to recover). The round trip used is the lowest
// seen lately, so queueing can't inflate the window.
//
// Adaptive bitrate: twice a second the Mac compares how long acks take with that lowest round
// trip. Frames queueing up (acks running late, or the window filling) cut the bitrate by a
// quarter; a clear link raises it again a tenth at a time, up to what the viewer asked for. So a
// worse link costs some sharpness instead of frames, and the frame rate stays at 60.

import AppKit
import ApplicationServices
import CoreMedia
import CoreVideo
import Foundation
import Network
import ScreenCaptureKit
import VideoToolbox

let version = "5"
/// MINILINK_TURBO_PORT lets a trial build run beside the installed one (with a test pattern).
let port: UInt16 = UInt16(ProcessInfo.processInfo.environment["MINILINK_TURBO_PORT"] ?? "") ?? 47800

func log(_ message: String) {
    let line = "\(ISO8601DateFormatter().string(from: Date())) \(message)\n"
    FileHandle.standardError.write(line.data(using: .utf8)!)
}

enum MsgType: UInt8 {
    case hello = 0x01, frame = 0x03, status = 0x05, stats = 0x06, cursor = 0x07
    case input = 0x10, keyframe = 0x11, settings = 0x12, ack = 0x13
}

func message(_ type: MsgType, _ payload: Data) -> Data {
    var d = Data(capacity: payload.count + 5)
    d.append(type.rawValue)
    let n = UInt32(payload.count)
    d.append(contentsOf: [UInt8(n >> 24 & 0xff), UInt8(n >> 16 & 0xff), UInt8(n >> 8 & 0xff), UInt8(n & 0xff)])
    d.append(payload)
    return d
}

func json(_ object: [String: Any]) -> Data {
    (try? JSONSerialization.data(withJSONObject: object)) ?? Data("{}".utf8)
}

// MARK: - Network

/// One viewer at a time; a new connection replaces the old one.
final class Server {
    let queue = DispatchQueue(label: "turbo.net")
    private var listener: NWListener?
    private var conn: NWConnection?

    var onConnect: (() -> Void)?
    var onDisconnect: (() -> Void)?
    var onMessage: ((UInt8, Data) -> Void)?

    func start() throws {
        // No Nagle: a small frame (a cursor move, a typed letter) goes out at once instead of
        // waiting for the previous one to be acknowledged.
        let tcp = NWProtocolTCP.Options()
        tcp.noDelay = true
        let params = NWParameters(tls: nil, tcp: tcp)
        params.requiredInterfaceType = .loopback
        params.allowLocalEndpointReuse = true
        let l = try NWListener(using: params, on: NWEndpoint.Port(rawValue: port)!)
        l.newConnectionHandler = { [weak self] c in self?.accept(c) }
        l.stateUpdateHandler = { state in log("listener: \(state)") }
        l.start(queue: queue)
        listener = l
    }

    private func accept(_ c: NWConnection) {
        if let old = conn {
            log("replacing previous viewer")
            old.cancel()
        }
        conn = c
        c.stateUpdateHandler = { [weak self, weak c] state in
            guard let self, let c else { return }
            switch state {
            case .ready:
                log("viewer connected")
                self.onConnect?()
                self.receiveHeader(c)
            case .failed(let e):
                log("viewer connection failed: \(e)")
                self.drop(c)
            case .cancelled:
                self.drop(c)
            default:
                break
            }
        }
        c.start(queue: queue)
    }

    private func drop(_ c: NWConnection) {
        guard conn === c else { return }
        conn = nil
        log("viewer disconnected")
        onDisconnect?()
    }

    private func receiveHeader(_ c: NWConnection) {
        c.receive(minimumIncompleteLength: 5, maximumLength: 5) { [weak self] data, _, isComplete, error in
            guard let self else { return }
            guard error == nil, let data, data.count == 5 else {
                if isComplete || error != nil { c.cancel() }
                return
            }
            let bytes = [UInt8](data)
            let length = Int(bytes[1]) << 24 | Int(bytes[2]) << 16 | Int(bytes[3]) << 8 | Int(bytes[4])
            if length == 0 {
                self.onMessage?(bytes[0], Data())
                self.receiveHeader(c)
                return
            }
            guard length < 1 << 20 else { c.cancel(); return }
            c.receive(minimumIncompleteLength: length, maximumLength: length) { body, _, _, error in
                guard error == nil, let body, body.count == length else { c.cancel(); return }
                self.onMessage?(bytes[0], body)
                self.receiveHeader(c)
            }
        }
    }

    /// Sends a message to the viewer, if one is connected. Call on `queue`.
    func send(_ type: MsgType, _ payload: Data) {
        conn?.send(content: message(type, payload), completion: .idempotent)
    }

    var connected: Bool { conn != nil }
}

// MARK: - Encoder

/// Hardware H.264 in low-latency mode, emitting Annex B with SPS/PPS before each keyframe.
final class Encoder {
    private var session: VTCompressionSession?
    private let onFrame: (Data, Bool, Int64) -> Void
    private let onDrop: () -> Void

    /// `onDrop` is called for each frame the encoder skipped (it does that to keep to the bitrate).
    init(width: Int, height: Int, fps: Int, bitrate: Int,
         onDrop: @escaping () -> Void, onFrame: @escaping (Data, Bool, Int64) -> Void) throws {
        self.onFrame = onFrame
        self.onDrop = onDrop
        var created: VTCompressionSession?
        let lowLatency = [kVTVideoEncoderSpecification_EnableLowLatencyRateControl: kCFBooleanTrue!] as CFDictionary
        var status = VTCompressionSessionCreate(
            allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_H264,
            encoderSpecification: lowLatency, imageBufferAttributes: nil, compressedDataAllocator: nil,
            outputCallback: nil, refcon: nil, compressionSessionOut: &created)
        if status != noErr {
            log("low-latency encoder unavailable (\(status)); using the standard one")
            status = VTCompressionSessionCreate(
                allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_H264,
                encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil,
                outputCallback: nil, refcon: nil, compressionSessionOut: &created)
        }
        guard status == noErr, let s = created else {
            throw NSError(domain: "turbo", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "VTCompressionSessionCreate failed: \(status)"])
        }
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: bitrate))
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: NSNumber(value: fps))
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: NSNumber(value: 0))
        // The link is reliable, so keyframes are only needed when a viewer joins or asks for one.
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: NSNumber(value: 100_000))
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ColorPrimaries, value: kCVImageBufferColorPrimaries_ITU_R_709_2)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_TransferFunction, value: kCVImageBufferTransferFunction_ITU_R_709_2)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_YCbCrMatrix, value: kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        VTCompressionSessionPrepareToEncodeFrames(s)
        session = s
        log("encoder ready: \(width)x\(height) @\(fps)fps, \(bitrate / 1_000_000) Mbps")
    }

    /// Changes the target bitrate of the running stream, without a keyframe or a restart.
    func setBitrate(_ bitrate: Int) {
        guard let session else { return }
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: bitrate))
    }

    func encode(_ buffer: CVPixelBuffer, pts: CMTime, forceKeyframe: Bool) {
        guard let session else { return }
        let props = forceKeyframe ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue!] as CFDictionary : nil
        VTCompressionSessionEncodeFrame(session, imageBuffer: buffer, presentationTimeStamp: pts, duration: .invalid,
                                        frameProperties: props, infoFlagsOut: nil) { [weak self] status, _, sample in
            guard let self else { return }
            guard status == noErr, let sample, sample.numSamples > 0 else {
                self.onDrop()
                return
            }
            self.emit(sample)
        }
    }

    private func emit(_ sample: CMSampleBuffer) {
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]]
        let notSync = attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false
        let isKey = !notSync
        let startCode: [UInt8] = [0, 0, 0, 1]
        var out = Data()

        if isKey, let format = CMSampleBufferGetFormatDescription(sample) {
            var count = 0
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, parameterSetIndex: 0, parameterSetPointerOut: nil,
                                                               parameterSetSizeOut: nil, parameterSetCountOut: &count,
                                                               nalUnitHeaderLengthOut: nil)
            for i in 0..<count {
                var ptr: UnsafePointer<UInt8>?
                var size = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, parameterSetIndex: i, parameterSetPointerOut: &ptr,
                                                                   parameterSetSizeOut: &size, parameterSetCountOut: nil,
                                                                   nalUnitHeaderLengthOut: nil)
                if let ptr {
                    out.append(contentsOf: startCode)
                    out.append(ptr, count: size)
                }
            }
        }

        guard let block = CMSampleBufferGetDataBuffer(sample) else { return }
        let total = CMBlockBufferGetDataLength(block)
        var avcc = [UInt8](repeating: 0, count: total)
        guard CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: total, destination: &avcc) == noErr else { return }
        // AVCC uses 4-byte big-endian lengths in front of each NAL unit; Annex B uses start codes.
        var offset = 0
        while offset + 4 <= total {
            let n = Int(avcc[offset]) << 24 | Int(avcc[offset + 1]) << 16 | Int(avcc[offset + 2]) << 8 | Int(avcc[offset + 3])
            offset += 4
            guard n > 0, offset + n <= total else { break }
            out.append(contentsOf: startCode)
            out.append(contentsOf: avcc[offset..<offset + n])
            offset += n
        }
        let pts = CMSampleBufferGetPresentationTimeStamp(sample)
        onFrame(out, isKey, Int64(CMTimeGetSeconds(pts) * 1_000_000))
    }

    func invalidate() {
        if let session {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(session)
        }
        session = nil
    }
}

// MARK: - Capture

final class Capture: NSObject, SCStreamOutput, SCStreamDelegate {
    let queue = DispatchQueue(label: "turbo.capture", qos: .userInteractive)
    private var stream: SCStream?
    private var encoder: Encoder?
    /// The newest picture, kept so it can be sent again (keyframe requests, catching up, sharpening).
    private var lastBuffer: CVPixelBuffer?
    private var forceKeyframe = true
    /// Frames encoded but not yet acknowledged by the viewer (see the top).
    private var inFlight = 0
    /// When each unacknowledged frame was encoded, oldest first, to measure the round trip.
    private var sentAt: [UInt64] = []
    /// The lowest round trip in the last ten seconds, in seconds; nil until measured.
    private var minRtt: Double?
    private var windowMin = Double.infinity
    private var windowStart = DispatchTime.now().uptimeNanoseconds
    private var fps = 60

    private var maxInFlight: Int {
        // A round trip's worth of frames, plus ~150 ms so a Wi-Fi latency spike (common: acks
        // come back over the same radio) doesn't stall a stream the link can actually carry.
        let rtt = minRtt ?? 0.02
        return max(8, min(90, Int(((rtt + 0.15) * Double(fps)).rounded(.up)) + 2))
    }

    // Adaptive bitrate (see the top).
    /// What the viewer asked for: the most the stream may use.
    private var targetBitrate = 16_000_000
    /// What the encoder is set to now.
    private(set) var bitrate = 16_000_000
    /// Each ack's round trip minus the lowest lately, in seconds, since the last adjustment.
    private var excess: [Double] = []
    /// Times a picture had to wait because the window was full, since the last adjustment.
    private var held = 0
    private var lastCut = DispatchTime.now().uptimeNanoseconds
    private var startedAt = DispatchTime.now().uptimeNanoseconds
    private var abrTimer: DispatchSourceTimer?
    private var floorBitrate: Int { max(1_500_000, targetBitrate / 8) }
    var onStats: (([String: Any]) -> Void)?
    /// A newer picture is waiting for the viewer to catch up.
    private var pending = false
    /// Re-encodes left for a picture that stopped changing. Each one sharpens it, since the first
    /// encode of a big change has to fit in the bitrate.
    private var refinesLeft = 0
    private var refineTimer: DispatchWorkItem?
    private var testTimer: DispatchSourceTimer?
    private var testPool: CVPixelBufferPool?
    private var testFrame = 0
    private var testNoise = false
    private(set) var width = 0
    private(set) var height = 0
    private(set) var displayID = CGMainDisplayID()
    var onFrame: ((Data, Bool, Int64) -> Void)?
    var onError: ((String) -> Void)?

    func start(fps: Int, bitrate: Int, maxWidth: Int, cursor: Bool, completion: @escaping (String?) -> Void) {
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { [weak self] content, error in
            guard let self else { return }
            guard let content else {
                completion("Screen Recording isn't allowed for MiniLink Turbo yet (\(error?.localizedDescription ?? "no content"))")
                return
            }
            let mainID = CGMainDisplayID()
            guard let display = content.displays.first(where: { $0.displayID == mainID }) ?? content.displays.first else {
                completion("The Mac has no display to capture")
                return
            }
            var w = display.width
            var h = display.height
            if let mode = CGDisplayCopyDisplayMode(display.displayID) {
                w = mode.pixelWidth
                h = mode.pixelHeight
            }
            if maxWidth > 0 && w > maxWidth {
                h = h * maxWidth / w
                w = maxWidth
            }
            w &= ~1
            h &= ~1

            let cfg = SCStreamConfiguration()
            cfg.width = w
            cfg.height = h
            cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(fps))
            cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            cfg.colorMatrix = CGDisplayStream.yCbCrMatrix_ITU_R_709_2
            cfg.showsCursor = cursor
            cfg.queueDepth = 6

            self.queue.async {
                self.width = w
                self.height = h
                self.displayID = display.displayID
                self.resetFlow(fps: fps)
                self.forceKeyframe = true
                do {
                    self.encoder?.invalidate()
                    self.encoder = try Encoder(width: w, height: h, fps: fps, bitrate: bitrate,
                                               onDrop: { [weak owner = self] in owner?.dropped() }) { [weak owner = self] data, key, ts in
                        owner?.onFrame?(data, key, ts)
                    }
                } catch {
                    completion("Couldn't start the video encoder: \(error.localizedDescription)")
                    return
                }
                self.startAdapting(target: bitrate)
                let s = SCStream(filter: SCContentFilter(display: display, excludingWindows: []), configuration: cfg, delegate: self)
                do {
                    try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: self.queue)
                } catch {
                    completion("Couldn't attach to the screen stream: \(error.localizedDescription)")
                    return
                }
                s.startCapture { error in
                    if let error {
                        completion("Couldn't start capturing: \(error.localizedDescription)")
                    } else {
                        log("capturing display \(display.displayID) at \(w)x\(h)")
                        completion(nil)
                    }
                }
                self.stream = s
            }
        }
    }

    /// Streams a moving test pattern instead of the screen. It needs no permission, so it checks the
    /// encoder, the tunnel and the viewer before Screen Recording is allowed.
    func startTestPattern(fps: Int, bitrate: Int, noise: Bool, completion: @escaping (String?) -> Void) {
        queue.async {
            self.testNoise = noise
            let w = 1920
            let h = 1080
            self.width = w
            self.height = h
            self.resetFlow(fps: fps)
            do {
                self.encoder?.invalidate()
                self.encoder = try Encoder(width: w, height: h, fps: fps, bitrate: bitrate,
                                               onDrop: { [weak owner = self] in owner?.dropped() }) { [weak owner = self] data, key, ts in
                    owner?.onFrame?(data, key, ts)
                }
            } catch {
                completion("Couldn't start the video encoder: \(error.localizedDescription)")
                return
            }
            self.startAdapting(target: bitrate)
            let attrs: [CFString: Any] = [
                kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                kCVPixelBufferWidthKey: w,
                kCVPixelBufferHeightKey: h,
                kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            ]
            CVPixelBufferPoolCreate(nil, nil, attrs as CFDictionary, &self.testPool)
            let timer = DispatchSource.makeTimerSource(queue: self.queue)
            timer.schedule(deadline: .now(), repeating: 1.0 / Double(fps))
            timer.setEventHandler { [weak owner = self] in owner?.drawTestFrame() }
            timer.resume()
            self.testTimer = timer
            log("streaming a test pattern at \(w)x\(h)")
            completion(nil)
        }
    }

    /// A grey gradient with a white bar sweeping across it.
    private func drawTestFrame() {
        var out: CVPixelBuffer?
        guard let pool = testPool, CVPixelBufferPoolCreatePixelBuffer(nil, pool, &out) == kCVReturnSuccess, let buffer = out else { return }
        CVPixelBufferLockBaseAddress(buffer, [])
        let w = CVPixelBufferGetWidthOfPlane(buffer, 0)
        let h = CVPixelBufferGetHeightOfPlane(buffer, 0)
        let luma = CVPixelBufferGetBaseAddressOfPlane(buffer, 0)!
        let lumaStride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
        let bar = testFrame * 12 % w
        for y in 0..<h {
            let row = luma + y * lumaStride
            memset(row, Int32(40 + y * 160 / h), w)
            memset(row + bar, 235, min(80, w - bar))
            if testNoise && y >= h / 4 && y < h * 3 / 4 {
                arc4random_buf(row + w / 4, w / 2)
            }
        }
        let chroma = CVPixelBufferGetBaseAddressOfPlane(buffer, 1)!
        let chromaStride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1)
        for y in 0..<CVPixelBufferGetHeightOfPlane(buffer, 1) {
            memset(chroma + y * chromaStride, 128, w)
        }
        CVPixelBufferUnlockBaseAddress(buffer, [])
        testFrame += 1
        lastBuffer = buffer
        submit(buffer)
    }

    func stop() {
        queue.async {
            self.testTimer?.cancel()
            self.testTimer = nil
            self.testPool = nil
            self.abrTimer?.cancel()
            self.abrTimer = nil
            self.refineTimer?.cancel()
            self.stream?.stopCapture { _ in }
            self.stream = nil
            self.encoder?.invalidate()
            self.encoder = nil
            self.lastBuffer = nil
        }
    }

    /// Sends a keyframe now, re-encoding the last picture if the screen isn't changing.
    func requestKeyframe() {
        queue.async {
            self.forceKeyframe = true
            if let buffer = self.lastBuffer { self.encode(buffer) }
        }
    }

    private func resetFlow(fps: Int) {
        self.fps = fps
        inFlight = 0
        sentAt.removeAll()
        pending = false
        forceKeyframe = true
        excess.removeAll()
        held = 0
    }

    /// Starts the twice-a-second bitrate adjustment. Call on `queue`.
    private func startAdapting(target: Int) {
        targetBitrate = target
        bitrate = target
        lastCut = DispatchTime.now().uptimeNanoseconds
        startedAt = lastCut
        abrTimer?.cancel()
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 0.5, repeating: 0.5)
        t.setEventHandler { [weak self] in self?.adapt() }
        t.resume()
        abrTimer = t
    }

    private func adapt() {
        let now = DispatchTime.now().uptimeNanoseconds
        // A queue building up shows as delay that never drops back during the interval (even the
        // quickest ack is late); Wi-Fi jitter makes some acks late but not all, so it's ignored.
        let standing = excess.min() ?? 0
        let warmingUp = now &- startedAt < 1_500_000_000
        let congested = !warmingUp && ((excess.count >= 4 && standing > 0.04) || held >= 3)
        var next = bitrate
        if congested {
            next = max(floorBitrate, Int(Double(bitrate) * 0.75))
            lastCut = now
        } else if now &- lastCut > 2_000_000_000, standing < 0.015, bitrate < targetBitrate {
            next = min(targetBitrate, Int(Double(bitrate) * 1.1))
        }
        if next != bitrate {
            bitrate = next
            encoder?.setBitrate(next)
        }
        excess.removeAll(keepingCapacity: true)
        held = 0
        onStats?([
            "bitrate": bitrate,
            "targetBitrate": targetBitrate,
            "rttMs": Int(((minRtt ?? 0) * 1000).rounded()),
            "window": maxInFlight,
        ])
    }

    /// The viewer received a frame; if a newer picture was held back, send it now.
    func ack() {
        queue.async {
            if !self.sentAt.isEmpty {
                self.measure(self.sentAt.removeFirst())
            }
            self.frameDone()
        }
    }

    /// The encoder skipped a frame (to keep to the bitrate), so no ack will come for it.
    func dropped() {
        queue.async {
            // It's almost always the frame just submitted.
            if !self.sentAt.isEmpty { self.sentAt.removeLast() }
            self.frameDone()
        }
    }

    private func frameDone() {
        inFlight = max(0, inFlight - 1)
        if pending, inFlight < maxInFlight, let buffer = lastBuffer {
            pending = false
            encode(buffer)
        }
    }

    private func measure(_ sent: UInt64) {
        let now = DispatchTime.now().uptimeNanoseconds
        let rtt = Double(now &- sent) / 1e9
        windowMin = min(windowMin, rtt)
        // Follow the round trip down at once, and up only once a whole window has been higher.
        if minRtt == nil || rtt < minRtt! { minRtt = rtt }
        if now &- windowStart > 10_000_000_000 {
            minRtt = windowMin
            windowMin = .infinity
            windowStart = now
        }
        excess.append(max(0, rtt - (minRtt ?? rtt)))
    }

    /// Encodes the picture now, or holds it back while the viewer is too far behind.
    private func submit(_ buffer: CVPixelBuffer) {
        if inFlight >= maxInFlight {
            if !pending { held += 1 }
            pending = true
            return
        }
        pending = false
        encode(buffer)
    }

    private func encode(_ buffer: CVPixelBuffer) {
        let key = forceKeyframe
        forceKeyframe = false
        inFlight += 1
        sentAt.append(DispatchTime.now().uptimeNanoseconds)
        // Host-clock timestamps keep re-encodes of an older picture in order.
        encoder?.encode(buffer, pts: CMClockGetTime(CMClockGetHostTimeClock()), forceKeyframe: key)
    }

    private func scheduleRefine(after seconds: Double) {
        refineTimer?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self, self.refinesLeft > 0, let buffer = self.lastBuffer else { return }
            self.refinesLeft -= 1
            self.submit(buffer)
            if self.refinesLeft > 0 { self.scheduleRefine(after: 0.4) }
        }
        refineTimer = item
        queue.asyncAfter(deadline: .now() + seconds, execute: item)
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, sample.isValid,
              let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let raw = attachments.first?[SCStreamFrameInfo.status] as? Int,
              SCFrameStatus(rawValue: raw) == .complete,
              let buffer = CMSampleBufferGetImageBuffer(sample) else { return }
        lastBuffer = buffer
        submit(buffer)
        refinesLeft = 2
        scheduleRefine(after: 0.15)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        log("capture stopped: \(error.localizedDescription)")
        onError?("Screen capture stopped: \(error.localizedDescription)")
    }
}

// MARK: - Input

/// Watches the Mac's cursor picture and reports it when it changes (arrow, I-beam, resize…), so the
/// viewer can draw the cursor itself, right where the mouse is, instead of a step behind in the video.
final class CursorWatcher {
    private var timer: Timer?
    private var last: Data?
    var onChange: (([String: Any]) -> Void)?

    /// Main thread only.
    func start() {
        guard timer == nil else { return }
        last = nil
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in self?.check() }
    }

    func stop() {
        timer?.invalidate()
        timer = nil
    }

    private func check() {
        guard let cursor = NSCursor.currentSystem else { return }
        let size = cursor.image.size
        guard size.width > 0, size.height > 0,
              let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2), pixelsHigh: Int(size.height * 2),
                                         bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                         colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else { return }
        rep.size = size
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        cursor.image.draw(in: NSRect(origin: .zero, size: size))
        NSGraphicsContext.restoreGraphicsState()
        guard let png = rep.representation(using: .png, properties: [:]), png != last else { return }
        last = png
        onChange?([
            "png": png.base64EncodedString(),
            "w": size.width, "h": size.height,
            "x": cursor.hotSpot.x, "y": cursor.hotSpot.y,
        ])
    }
}

/// Switches the main display to the mode Turbo Ultra asks for, and back to the one it had.
final class DisplayMode {
    private var saved: (id: CGDirectDisplayID, mode: CGDisplayMode)?

    /// Uses the mode that looks like width x height, Retina (twice the pixels) or not as asked, at
    /// the refresh rate nearest hz. Returns what it chose, or nil if the display has no such mode.
    func use(width: Int, height: Int, hz: Double, retina: Bool) -> String? {
        let id = CGMainDisplayID()
        let options = [kCGDisplayShowDuplicateLowResolutionModes as String: true] as CFDictionary
        guard let modes = CGDisplayCopyAllDisplayModes(id, options) as? [CGDisplayMode],
              let current = CGDisplayCopyDisplayMode(id) else { return nil }
        let score = { (m: CGDisplayMode) -> Double in
            ((m.pixelWidth >= m.width * 2) == retina ? 1000 : 0) - abs((m.refreshRate > 0 ? m.refreshRate : 60) - hz)
        }
        guard let best = modes
            .filter({ $0.width == width && $0.height == height && $0.isUsableForDesktopGUI() })
            .max(by: { score($0) < score($1) }) else { return nil }
        if saved?.id != id { saved = (id, current) }
        if best.ioDisplayModeID != current.ioDisplayModeID { configure(id, best) }
        return "\(best.width)x\(best.height) (\(best.pixelWidth)x\(best.pixelHeight) pixels) @\(Int(best.refreshRate.rounded()))Hz"
    }

    /// Puts back the mode the display had before use(); nothing if it wasn't switched.
    func restore() {
        guard let saved else { return }
        self.saved = nil
        if CGDisplayCopyDisplayMode(saved.id)?.ioDisplayModeID != saved.mode.ioDisplayModeID {
            configure(saved.id, saved.mode)
            log("display back to \(saved.mode.width)x\(saved.mode.height)")
        }
    }

    private func configure(_ id: CGDirectDisplayID, _ mode: CGDisplayMode) {
        var config: CGDisplayConfigRef?
        guard CGBeginDisplayConfiguration(&config) == .success, let config else { return }
        CGConfigureDisplayWithDisplayMode(config, id, mode, nil)
        let err = CGCompleteDisplayConfiguration(config, .forSession)
        if err != .success { log("couldn't switch the display mode (error \(err.rawValue))") }
    }
}

/// Whether macOS lets the helper send mouse and keyboard events.
func canControlInput() -> Bool {
    CGPreflightPostEventAccess() || AXIsProcessTrusted()
}

/// Applies mouse and keyboard events to the captured display. Needs the Accessibility permission.
final class Input {
    private let source = CGEventSource(stateID: .hidSystemState)
    private var buttons = Set<Int>()
    private var flags: CGEventFlags = []
    var displayID = CGMainDisplayID()

    /// Converts the viewer's 0...1 position to global screen coordinates.
    private func point(_ e: [String: Any]) -> CGPoint {
        let bounds = CGDisplayBounds(displayID)
        let x = min(max(e["x"] as? Double ?? 0, 0), 1)
        let y = min(max(e["y"] as? Double ?? 0, 0), 1)
        return CGPoint(x: bounds.minX + x * (bounds.width - 1), y: bounds.minY + y * (bounds.height - 1))
    }

    private func post(_ event: CGEvent?) {
        event?.post(tap: .cghidEventTap)
    }

    func handle(_ e: [String: Any]) {
        guard let t = e["t"] as? String else { return }
        switch t {
        case "move":
            let type: CGEventType
            let button: CGMouseButton
            if buttons.contains(0) { type = .leftMouseDragged; button = .left }
            else if buttons.contains(2) { type = .rightMouseDragged; button = .right }
            else if buttons.contains(1) { type = .otherMouseDragged; button = .center }
            else { type = .mouseMoved; button = .left }
            let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: point(e), mouseButton: button)
            ev?.flags = flags
            post(ev)
        case "down", "up":
            let b = e["b"] as? Int ?? 0
            let down = t == "down"
            if down { buttons.insert(b) } else { buttons.remove(b) }
            let type: CGEventType
            let button: CGMouseButton
            switch b {
            case 2: type = down ? .rightMouseDown : .rightMouseUp; button = .right
            case 1: type = down ? .otherMouseDown : .otherMouseUp; button = .center
            default: type = down ? .leftMouseDown : .leftMouseUp; button = .left
            }
            let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: point(e), mouseButton: button)
            ev?.setIntegerValueField(.mouseEventClickState, value: Int64(e["clicks"] as? Int ?? 1))
            ev?.flags = flags
            post(ev)
        case "scroll":
            let dy = Int32((e["dy"] as? Double ?? 0).rounded())
            let dx = Int32((e["dx"] as? Double ?? 0).rounded())
            let ev = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 2, wheel1: -dy, wheel2: -dx, wheel3: 0)
            ev?.flags = flags
            post(ev)
        case "key":
            guard let code = e["code"] as? String, let vk = keyCodes[code] else { return }
            let down = e["down"] as? Bool ?? true
            if let f = modifierFlags[code] {
                if down { flags.insert(f) } else { flags.remove(f) }
            }
            let ev = CGEvent(keyboardEventSource: source, virtualKey: vk, keyDown: down)
            ev?.flags = flags
            if e["repeat"] as? Bool == true { ev?.setIntegerValueField(.keyboardEventAutorepeat, value: 1) }
            post(ev)
        case "release":
            // The viewer lost focus or left: let go of anything still held so nothing stays stuck down.
            for (code, flag) in modifierFlags where flags.contains(flag) {
                post(CGEvent(keyboardEventSource: source, virtualKey: keyCodes[code]!, keyDown: false))
            }
            flags = []
            buttons.removeAll()
        default:
            break
        }
    }
}

let modifierFlags: [String: CGEventFlags] = [
    "ShiftLeft": .maskShift, "ShiftRight": .maskShift,
    "ControlLeft": .maskControl, "ControlRight": .maskControl,
    "AltLeft": .maskAlternate, "AltRight": .maskAlternate,
    "MetaLeft": .maskCommand, "MetaRight": .maskCommand,
]

/// Browser KeyboardEvent.code -> macOS virtual key code (Carbon kVK_*).
let keyCodes: [String: CGKeyCode] = [
    "KeyA": 0x00, "KeyS": 0x01, "KeyD": 0x02, "KeyF": 0x03, "KeyH": 0x04, "KeyG": 0x05, "KeyZ": 0x06, "KeyX": 0x07,
    "KeyC": 0x08, "KeyV": 0x09, "IntlBackslash": 0x0A, "KeyB": 0x0B, "KeyQ": 0x0C, "KeyW": 0x0D, "KeyE": 0x0E,
    "KeyR": 0x0F, "KeyY": 0x10, "KeyT": 0x11, "Digit1": 0x12, "Digit2": 0x13, "Digit3": 0x14, "Digit4": 0x15,
    "Digit6": 0x16, "Digit5": 0x17, "Equal": 0x18, "Digit9": 0x19, "Digit7": 0x1A, "Minus": 0x1B, "Digit8": 0x1C,
    "Digit0": 0x1D, "BracketRight": 0x1E, "KeyO": 0x1F, "KeyU": 0x20, "BracketLeft": 0x21, "KeyI": 0x22,
    "KeyP": 0x23, "Enter": 0x24, "KeyL": 0x25, "KeyJ": 0x26, "Quote": 0x27, "KeyK": 0x28, "Semicolon": 0x29,
    "Backslash": 0x2A, "Comma": 0x2B, "Slash": 0x2C, "KeyN": 0x2D, "KeyM": 0x2E, "Period": 0x2F, "Tab": 0x30,
    "Space": 0x31, "Backquote": 0x32, "Backspace": 0x33, "Escape": 0x35, "MetaRight": 0x36, "MetaLeft": 0x37,
    "ShiftLeft": 0x38, "CapsLock": 0x39, "AltLeft": 0x3A, "ControlLeft": 0x3B, "ShiftRight": 0x3C,
    "AltRight": 0x3D, "ControlRight": 0x3E, "F17": 0x40, "NumpadDecimal": 0x41, "NumpadMultiply": 0x43,
    "NumpadAdd": 0x45, "NumLock": 0x47, "AudioVolumeUp": 0x48, "AudioVolumeDown": 0x49, "AudioVolumeMute": 0x4A,
    "NumpadDivide": 0x4B, "NumpadEnter": 0x4C, "NumpadSubtract": 0x4E, "F18": 0x4F, "F19": 0x50,
    "NumpadEqual": 0x51, "Numpad0": 0x52, "Numpad1": 0x53, "Numpad2": 0x54, "Numpad3": 0x55, "Numpad4": 0x56,
    "Numpad5": 0x57, "Numpad6": 0x58, "Numpad7": 0x59, "F20": 0x5A, "Numpad8": 0x5B, "Numpad9": 0x5C,
    "F5": 0x60, "F6": 0x61, "F7": 0x62, "F3": 0x63, "F8": 0x64, "F9": 0x65, "F11": 0x67, "F13": 0x69,
    "F16": 0x6A, "F14": 0x6B, "F10": 0x6D, "F12": 0x6F, "F15": 0x71, "Insert": 0x72, "Home": 0x73,
    "PageUp": 0x74, "Delete": 0x75, "F4": 0x76, "End": 0x77, "F2": 0x78, "PageDown": 0x79, "F1": 0x7A,
    "ArrowLeft": 0x7B, "ArrowRight": 0x7C, "ArrowDown": 0x7D, "ArrowUp": 0x7E,
]

// MARK: - Main

final class Turbo {
    let server = Server()
    let capture = Capture()
    let input = Input()
    let displayMode = DisplayMode()
    let cursorWatcher = CursorWatcher()
    /// Leave the cursor out of the picture and send its shape instead (Turbo Ultra).
    var localCursor = false
    var fps = 60
    var bitrate = 16_000_000
    var maxWidth = 0
    /// "pattern" or "noise" to stream a made-up picture instead of the screen; see the top.
    var test: String?
    private var capturing = false
    private var displayChange: DispatchWorkItem?

    func run() {
        let screen = CGPreflightScreenCaptureAccess()
        let control = canControlInput()
        log("MiniLink Turbo \(version) starting; Screen Recording \(screen ? "allowed" : "NOT allowed"), Accessibility \(control ? "allowed" : "NOT allowed")")
        // These show macOS's prompts on the Mac's screen; the switches live in System Settings →
        // Privacy & Security. The Accessibility request is what adds the helper to that list, which
        // macOS 27 calls Device Control and Data Access. CGRequestPostEventAccess didn't add it.
        if !screen { CGRequestScreenCaptureAccess() }
        if !control {
            let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(options)
        }

        capture.onFrame = { [weak self] data, key, ts in
            guard let self else { return }
            var payload = Data(capacity: data.count + 9)
            payload.append(key ? 1 : 0)
            for shift in stride(from: 56, through: 0, by: -8) { payload.append(UInt8(UInt64(bitPattern: ts) >> UInt64(shift) & 0xff)) }
            payload.append(data)
            self.server.queue.async { self.server.send(.frame, payload) }
        }
        cursorWatcher.onChange = { [weak self] shape in
            guard let self else { return }
            self.server.queue.async { self.server.send(.cursor, json(shape)) }
        }
        capture.onStats = { [weak self] stats in
            guard let self else { return }
            self.server.queue.async { self.server.send(.stats, json(stats)) }
        }
        capture.onError = { [weak self] message in
            guard let self else { return }
            self.server.queue.async {
                self.capturing = false
                self.server.send(.status, json(["message": message, "code": "capture"]))
            }
        }

        server.onConnect = { [weak self] in self?.hello() }
        server.onDisconnect = { [weak self] in self?.stopStreaming() }
        server.onMessage = { [weak self] type, body in self?.handle(type, body) }

        // A display was added, removed or changed resolution: restart the stream to match.
        CGDisplayRegisterReconfigurationCallback({ _, flags, info in
            guard let info, !flags.contains(.beginConfigurationFlag) else { return }
            Unmanaged<Turbo>.fromOpaque(info).takeUnretainedValue().displaysChanged()
        }, Unmanaged.passUnretained(self).toOpaque())

        do {
            try server.start()
            log("listening on 127.0.0.1:\(port)")
        } catch {
            log("couldn't listen on port \(port): \(error)")
            exit(1)
        }
    }

    /// Called on the main thread, possibly several times per change.
    func displaysChanged() {
        displayChange?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self, self.capturing else { return }
            log("displays changed; restarting the stream")
            self.startStreaming()
        }
        displayChange = item
        server.queue.asyncAfter(deadline: .now() + 1.5, execute: item)
    }

    private func hello() {
        server.send(.hello, json([
            "version": version,
            "screen": CGPreflightScreenCaptureAccess(),
            "input": canControlInput(),
            "width": capture.width,
            "height": capture.height,
        ]))
    }

    private func startStreaming() {
        capture.stop()
        capturing = true
        let started: (String?) -> Void = { [weak self] problem in
            guard let self else { return }
            self.server.queue.async {
                if let problem {
                    log(problem)
                    self.capturing = false
                    let code = CGPreflightScreenCaptureAccess() ? "capture" : "screen-permission"
                    self.server.send(.status, json(["message": problem, "code": code]))
                } else if !self.server.connected {
                    // The viewer left while capture was starting.
                    self.stopStreaming()
                    return
                } else {
                    let id = self.capture.displayID
                    DispatchQueue.main.async { self.input.displayID = id }
                }
                self.hello()
            }
        }
        if let test {
            capture.startTestPattern(fps: fps, bitrate: bitrate, noise: test == "noise", completion: started)
        } else {
            capture.start(fps: fps, bitrate: bitrate, maxWidth: maxWidth, cursor: !localCursor, completion: started)
        }
    }

    private func stopStreaming() {
        capturing = false
        capture.stop()
        DispatchQueue.main.async {
            self.input.handle(["t": "release"])
            self.displayMode.restore()
            self.cursorWatcher.stop()
        }
    }

    private func handle(_ type: UInt8, _ body: Data) {
        switch MsgType(rawValue: type) {
        case .input:
            guard let e = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any] else { return }
            DispatchQueue.main.async { self.input.handle(e) }
        case .ack:
            capture.ack()
        case .keyframe:
            capture.requestKeyframe()
        case .settings:
            guard let s = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any] else { return }
            if let v = s["fps"] as? Int { fps = min(max(v, 5), 120) }
            if let v = s["bitrate"] as? Int { bitrate = min(max(v, 1_000_000), 80_000_000) }
            if let v = s["maxWidth"] as? Int { maxWidth = max(v, 0) }
            test = s["test"] as? String
            localCursor = s["localCursor"] as? Bool ?? false
            log("settings: \(fps) fps, \(bitrate / 1_000_000) Mbps, max width \(maxWidth == 0 ? "native" : String(maxWidth))\(test.map { ", test \($0)" } ?? "")")
            let display = s["display"] as? [String: Any]
            DispatchQueue.main.async {
                if let d = display, let w = d["width"] as? Int, let h = d["height"] as? Int {
                    let hz = (d["hz"] as? NSNumber)?.doubleValue ?? 60
                    let retina = d["retina"] as? Bool ?? true
                    log("Ultra display: " + (self.displayMode.use(width: w, height: h, hz: hz, retina: retina) ?? "this display has no \(w)x\(h) mode"))
                } else {
                    self.displayMode.restore()
                }
                if self.localCursor { self.cursorWatcher.start() } else { self.cursorWatcher.stop() }
                self.server.queue.async { self.startStreaming() }
            }
        default:
            break
        }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let turbo = Turbo()
turbo.run()
app.run()
