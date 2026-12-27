import AVFoundation
import SwiftUI
import UIKit

enum CameraProblem: Equatable { case refused, unavailable }

/// Live camera picture that reports every new QR code it sees.
struct QRScannerView: UIViewControllerRepresentable {
    let onCode: (String) -> Void
    let onProblem: (CameraProblem) -> Void

    func makeUIViewController(context: Context) -> QRScannerController {
        let c = QRScannerController()
        c.onCode = onCode
        c.onProblem = onProblem
        return c
    }

    func updateUIViewController(_ c: QRScannerController, context: Context) {
        c.onCode = onCode
        c.onProblem = onProblem
    }

    static func dismantleUIViewController(_ c: QRScannerController, coordinator: ()) {
        c.stop()
    }
}

final class QRScannerController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onCode: ((String) -> Void)?
    var onProblem: ((CameraProblem) -> Void)?

    private let capture = AVCaptureSession()
    private let queue = DispatchQueue(label: "qr-scanner")
    private var preview: AVCaptureVideoPreviewLayer?
    private var configured = false
    private var lastCode: String?

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        view.isAccessibilityElement = true
        view.accessibilityLabel = "Camera. Point it at the code on the PC screen."
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        Task { [weak self] in
            var allowed = AVCaptureDevice.authorizationStatus(for: .video) == .authorized
            if !allowed, AVCaptureDevice.authorizationStatus(for: .video) == .notDetermined {
                allowed = await AVCaptureDevice.requestAccess(for: .video)
            }
            guard let self else { return }
            if allowed {
                self.begin()
            } else {
                self.onProblem?(.refused)
            }
        }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        stop()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        preview?.frame = view.bounds
        updateOrientation()
    }

    private func begin() {
        if !configured {
            guard let camera = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: camera),
                  capture.canAddInput(input) else {
                onProblem?(.unavailable)
                return
            }
            let output = AVCaptureMetadataOutput()
            capture.beginConfiguration()
            capture.addInput(input)
            guard capture.canAddOutput(output) else {
                capture.commitConfiguration()
                onProblem?(.unavailable)
                return
            }
            capture.addOutput(output)
            output.setMetadataObjectsDelegate(self, queue: .main)
            // Only valid once the output belongs to a session with a camera.
            if output.availableMetadataObjectTypes.contains(.qr) {
                output.metadataObjectTypes = [.qr]
            }
            capture.commitConfiguration()
            let layer = AVCaptureVideoPreviewLayer(session: capture)
            layer.videoGravity = .resizeAspectFill
            layer.frame = view.bounds
            view.layer.addSublayer(layer)
            preview = layer
            configured = true
            updateOrientation()
        }
        let running = self.capture
        queue.async {
            if !running.isRunning { running.startRunning() }
        }
    }

    func stop() {
        let capture = self.capture
        queue.async {
            if capture.isRunning { capture.stopRunning() }
        }
    }

    private func updateOrientation() {
        guard let connection = preview?.connection, connection.isVideoOrientationSupported else { return }
        switch view.window?.windowScene?.interfaceOrientation {
        case .landscapeLeft: connection.videoOrientation = .landscapeLeft
        case .landscapeRight: connection.videoOrientation = .landscapeRight
        case .portraitUpsideDown: connection.videoOrientation = .portraitUpsideDown
        default: connection.videoOrientation = .portrait
        }
    }

    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject], from connection: AVCaptureConnection) {
        for case let code as AVMetadataMachineReadableCodeObject in metadataObjects {
            guard let text = code.stringValue, text != lastCode else { continue }
            lastCode = text
            onCode?(text)
            return
        }
    }
}
