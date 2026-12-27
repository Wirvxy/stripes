//! Message layouts. All integers are little-endian.
pub const VERSION: u8 = 1;
pub const DEFAULT_PORT: u16 = 47800;

pub const KIND_HELLO: u8 = 1;
pub const KIND_WELCOME: u8 = 2;
pub const KIND_DATA: u8 = 3;

/// Fits inside a Tailscale / WireGuard tunnel (MTU 1280) without IP fragmentation.
pub const MAX_DATAGRAM: usize = 1200;
pub const HDR: usize = 9;
pub const TAG: usize = 16;
pub const VIDEO_HDR: usize = 28;
pub const SHARD: usize = MAX_DATAGRAM - HDR - TAG - VIDEO_HDR;

pub const MSG_VIDEO: u8 = 0x10;
pub const MSG_CURSOR_SHAPE: u8 = 0x12;
pub const MSG_STATE: u8 = 0x13;
pub const MSG_FEEDBACK: u8 = 0x20;
pub const MSG_INPUT: u8 = 0x21;
pub const MSG_BYE: u8 = 0x23;

pub const FLAG_KEY: u8 = 1;
pub const FLAG_HEVC: u8 = 2;
/// In a NACK: "I have nothing of this frame, send all of it".
pub const ALL_SHARDS: u16 = 0xFFFF;

pub const EV_BUTTON_DOWN: u8 = 1;
pub const EV_BUTTON_UP: u8 = 2;
pub const EV_WHEEL: u8 = 3;
pub const EV_KEY_DOWN: u8 = 4;
pub const EV_KEY_UP: u8 = 5;
pub const EV_CHAR: u8 = 6;

pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self(b)
    }
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }
    pub fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.bytes(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Option<u64> {
        self.bytes(8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }
}

macro_rules! put {
    ($o:expr, $($v:expr),* $(,)?) => { $( $o.extend_from_slice(&$v.to_le_bytes()); )* };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoHeader {
    pub flags: u8,
    pub frame: u32,
    /// Data shards are 0..count, parity shards count..count+parity.
    pub shard: u16,
    pub count: u16,
    pub parity: u16,
    pub len: u32,
    pub capture_us: u64,
    /// Capture-to-encoded time on the host, for the latency display.
    pub encode_us: u32,
}

impl VideoHeader {
    pub fn write(&self, o: &mut Vec<u8>) {
        o.push(MSG_VIDEO);
        o.push(self.flags);
        put!(o, self.frame, self.shard, self.count, self.parity, self.len, self.capture_us, self.encode_us);
    }
    pub fn read(r: &mut Reader) -> Option<Self> {
        Some(Self {
            flags: r.u8()?,
            frame: r.u32()?,
            shard: r.u16()?,
            count: r.u16()?,
            parity: r.u16()?,
            len: r.u32()?,
            capture_us: r.u64()?,
            encode_us: r.u32()?,
        })
    }
}

/// Host to client: everything the client needs to resynchronise. Newest one wins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Client clock from the feedback this answers, or 0.
    pub echo_us: u64,
    pub host_us: u64,
    pub input_ack: u32,
    pub cursor_ack: u32,
    pub last_frame: u32,
    pub cursor_visible: bool,
    pub cursor_shape: u32,
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub width: u16,
    pub height: u16,
    pub kbps: u32,
}

impl State {
    pub fn write(&self, o: &mut Vec<u8>) {
        o.push(MSG_STATE);
        put!(o, self.echo_us, self.host_us, self.input_ack, self.cursor_ack, self.last_frame);
        o.push(self.cursor_visible as u8);
        put!(o, self.cursor_shape, self.cursor_x, self.cursor_y, self.width, self.height, self.kbps);
    }
    pub fn read(r: &mut Reader) -> Option<Self> {
        Some(Self {
            echo_us: r.u64()?,
            host_us: r.u64()?,
            input_ack: r.u32()?,
            cursor_ack: r.u32()?,
            last_frame: r.u32()?,
            cursor_visible: r.u8()? != 0,
            cursor_shape: r.u32()?,
            cursor_x: r.u16()?,
            cursor_y: r.u16()?,
            width: r.u16()?,
            height: r.u16()?,
            kbps: r.u32()?,
        })
    }
}

/// Client to host, about 100 times a second. Doubles as ping, config and loss report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Feedback {
    pub client_us: u64,
    pub highest_seq: u64,
    pub received: u32,
    pub rtt_us: u32,
    pub have_shape: u32,
    pub want_key: bool,
    /// Limits picked by the user; 0 = no limit.
    pub max_width: u16,
    pub max_kbps: u32,
    pub hevc: bool,
    pub nacks: Vec<(u32, u16)>,
}

pub const MAX_NACKS: usize = 180;

impl Feedback {
    pub fn write(&self, o: &mut Vec<u8>) {
        o.push(MSG_FEEDBACK);
        put!(o, self.client_us, self.highest_seq, self.received, self.rtt_us, self.have_shape);
        o.push(self.want_key as u8);
        put!(o, self.max_width, self.max_kbps);
        o.push(self.hevc as u8);
        let n = self.nacks.len().min(MAX_NACKS);
        o.push(n as u8);
        for (f, s) in &self.nacks[..n] {
            put!(o, f, s);
        }
    }
    pub fn read(r: &mut Reader) -> Option<Self> {
        let mut f = Self {
            client_us: r.u64()?,
            highest_seq: r.u64()?,
            received: r.u32()?,
            rtt_us: r.u32()?,
            have_shape: r.u32()?,
            want_key: r.u8()? != 0,
            max_width: r.u16()?,
            max_kbps: r.u32()?,
            hevc: r.u8()? != 0,
            nacks: Vec::new(),
        };
        for _ in 0..r.u8()? {
            f.nacks.push((r.u32()?, r.u16()?));
        }
        Some(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub id: u32,
    pub kind: u8,
    /// Mouse button (0 left, 1 right, 2 middle), virtual key, or UTF-16 unit.
    pub code: u16,
    /// Wheel: low 16 bits vertical, high 16 bits horizontal (120 = one notch).
    pub value: i32,
    pub x: u16,
    pub y: u16,
}

/// Client to host. Repeats every event until the host acknowledges it, so a lost packet costs
/// nothing but the resend interval, and a click can never be dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Input {
    /// 0 = the client has not moved the cursor.
    pub cursor_seq: u32,
    pub x: u16,
    pub y: u16,
    pub events: Vec<Event>,
}

pub const MAX_EVENTS: usize = 70;

impl Input {
    pub fn write(&self, o: &mut Vec<u8>) {
        o.push(MSG_INPUT);
        put!(o, self.cursor_seq, self.x, self.y);
        let n = self.events.len().min(MAX_EVENTS);
        o.push(n as u8);
        for e in &self.events[..n] {
            put!(o, e.id);
            o.push(e.kind);
            put!(o, e.code, e.value, e.x, e.y);
        }
    }
    pub fn read(r: &mut Reader) -> Option<Self> {
        let mut i = Self { cursor_seq: r.u32()?, x: r.u16()?, y: r.u16()?, events: Vec::new() };
        for _ in 0..r.u8()? {
            i.events.push(Event {
                id: r.u32()?,
                kind: r.u8()?,
                code: r.u16()?,
                value: r.u32()? as i32,
                x: r.u16()?,
                y: r.u16()?,
            });
        }
        Some(i)
    }
}

/// Cursor bitmap, premultiplied BGRA, split over as many datagrams as needed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CursorShape {
    pub id: u32,
    pub width: u16,
    pub height: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    pub bgra: Vec<u8>,
}

pub const SHAPE_CHUNK: usize = 1100;
/// Larger cursor images are ignored on both sides.
pub const MAX_SHAPE_SIDE: u16 = 512;

impl CursorShape {
    pub fn chunks(&self) -> impl Iterator<Item = Vec<u8>> + '_ {
        self.bgra.chunks(SHAPE_CHUNK).enumerate().map(|(i, c)| {
            let mut o = Vec::with_capacity(c.len() + 24);
            o.push(MSG_CURSOR_SHAPE);
            put!(o, self.id, self.width, self.height, self.hot_x, self.hot_y, (i * SHAPE_CHUNK) as u32);
            o.extend_from_slice(c);
            o
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut o = Vec::new();
        let v = VideoHeader { flags: 3, frame: 7, shard: 2, count: 9, parity: 1, len: 9999, capture_us: 1 << 40, encode_us: 4000 };
        v.write(&mut o);
        assert_eq!(o.len(), VIDEO_HDR);
        assert_eq!(VideoHeader::read(&mut Reader::new(&o[1..])), Some(v));

        o.clear();
        let s = State { echo_us: 5, host_us: 6, input_ack: 7, cursor_ack: 8, last_frame: 9, cursor_visible: true, cursor_shape: 1, cursor_x: 2, cursor_y: 3, width: 1920, height: 1080, kbps: 20000 };
        s.write(&mut o);
        assert_eq!(State::read(&mut Reader::new(&o[1..])), Some(s));

        o.clear();
        let f = Feedback { client_us: 1, highest_seq: 2, received: 3, rtt_us: 4, have_shape: 5, want_key: true, max_width: 6, max_kbps: 7, hevc: true, nacks: vec![(1, 2), (3, ALL_SHARDS)] };
        f.write(&mut o);
        assert_eq!(Feedback::read(&mut Reader::new(&o[1..])), Some(f));

        o.clear();
        let i = Input { cursor_seq: 1, x: 2, y: 3, events: vec![Event { id: 1, kind: EV_WHEEL, code: 0, value: -120, x: 4, y: 5 }] };
        i.write(&mut o);
        assert_eq!(Input::read(&mut Reader::new(&o[1..])), Some(i));
        // Truncated input must not panic or be half-applied.
        for n in 1..o.len() {
            assert!(Input::read(&mut Reader::new(&o[1..n])).is_none());
        }
    }

    #[test]
    fn biggest_messages_fit() {
        let mut o = Vec::new();
        Feedback { nacks: vec![(0, 0); 500], ..Default::default() }.write(&mut o);
        assert!(o.len() + HDR + TAG <= MAX_DATAGRAM);
        o.clear();
        let e = Event { id: 0, kind: 0, code: 0, value: 0, x: 0, y: 0 };
        Input { events: vec![e; 500], ..Default::default() }.write(&mut o);
        assert!(o.len() + HDR + TAG <= MAX_DATAGRAM);
    }
}
