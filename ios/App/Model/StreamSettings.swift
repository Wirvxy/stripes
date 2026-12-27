struct StreamSettings: Codable, Equatable {
    /// 0 = automatic.
    var maxKbps: Int = 0
    /// 0 = native.
    var maxWidth: Int = 0
    var hevc: Bool = false
}
