# Protocol, version 1

One UDP socket on the PC (port 47800 by default), one phone at a time. Integers are little-endian.
The source of truth is `crates/proto/src`; the Swift code in `ios/App/Net` mirrors it, and
`crates/proto/vectors.txt` holds test vectors that both sides check.

## Pairing

The PC shows this text as a QR code:

    PCR1:NAME:PORT:<64 hex digits>:ADDRESS[:ADDRESS...]

The hex digits are a random 256-bit pairing key (PSK). It never crosses the network. The addresses are
the PC's IPv4 addresses, including the one from a VPN, and the phone tries all of them at once.

## Handshake

| Message | Layout (84 bytes) |
|---|---|
| HELLO, phone to PC | `1`, version, 2 zero bytes, X25519 public key (32), nonce (16), tag (32) |
| WELCOME, PC to phone | `2`, then the same fields |

- `auth = HKDF-SHA256(salt "", PSK, "pcr1 auth")`, 32 bytes
- HELLO tag: `HMAC-SHA256(auth, "pcr1 hello" || first 52 bytes)`
- WELCOME tag: `HMAC-SHA256(auth, "pcr1 welcome" || whole HELLO || first 52 bytes)`
- Keys: `HKDF-SHA256(salt SHA-256(HELLO || WELCOME), X25519 secret || PSK, "pcr1 keys")`, 64 bytes. The
  first half encrypts phone to PC, the second half PC to phone.

The key pairs are new for every connection, so learning the pairing key later does not reveal old
sessions. A HELLO with a wrong tag gets no answer. A HELLO that arrives again over another route gets the
same WELCOME for 30 seconds, and after that no answer. The PC switches to a new session only after a valid
encrypted packet, so a replayed HELLO cannot disconnect anyone. A session ends with BYE or after 3 seconds of silence; the PC then releases all
keys and buttons.

## Encrypted packets

`3`, sequence number (8), ciphertext, tag (16). At most 1200 bytes, which fits a Tailscale or WireGuard
tunnel without fragmentation.

AES-256-GCM. The nonce is 4 zero bytes and the sequence number; the 9 header bytes are authenticated.
Sequence numbers start at 1. A window of 2048 numbers rejects replays. The PC answers to the address of
the newest valid packet, so the phone may change networks.

The first byte of the plaintext is the message type:

| Type | Direction | Fields after the type |
|---|---|---|
| `0x10` VIDEO | to phone | flags u8 (1 key, 2 HEVC), frame u32, shard u16, count u16, parity u16, length u32, capture time u64, encode time u32, data |
| `0x12` CURSOR_SHAPE | to phone | id u32, width u16, height u16, hot spot x u16, y u16, offset u32, premultiplied BGRA |
| `0x13` STATE | to phone | echo u64, PC clock u64, input ack u32, cursor ack u32, last frame u32, visible u8, shape id u32, cursor x u16, y u16, screen width u16, height u16, kbps u32 |
| `0x20` FEEDBACK | to PC | phone clock u64, highest sequence u64, packets received u32, round trip u32, shape id held u32, want keyframe u8, max width u16, max kbps u32, HEVC u8, n u8, n × (frame u32, shard u16) |
| `0x21` INPUT | to PC | cursor sequence u32, x u16, y u16, n u8, n × event |
| `0x23` BYE | to PC | none |

Times are in microseconds. Cursor positions run from 0 to 65535 across the screen.

An event is id u32, kind u8, code u16, value i32, x u16, y u16. Kinds: 1 button down, 2 button up (code
0 left, 1 right, 2 middle), 3 wheel (value: low 16 bits vertical, high 16 bits horizontal, 120 per notch),
4 key down, 5 key up (code is a Windows virtual key), 6 character (code is a UTF-16 unit).

STATE and FEEDBACK carry complete state rather than changes, so the newest one repairs any loss. The
phone repeats every event until STATE acknowledges it, and the PC applies each id once: a click can be
late, but not lost or doubled. The cursor is sent separately from the video, so the phone draws it at once.

## Video and loss

A frame is cut into `count` data shards of 1147 bytes (the last may be shorter), followed by `parity` XOR
shards. Parity shard `j` covers the data shards `i` with `i mod parity = j`, so it repairs one loss in each
group and a burst of up to `parity` packets.

- The phone lists missing shards in FEEDBACK. Shard `0xFFFF` asks for a whole frame. It asks again after
  one round trip plus 4 ms. The PC keeps the last 64 frames, and limits how often it repeats a shard and
  how much it repeats in total.
- Frames are decoded strictly in order. If one is still incomplete after 60 ms plus three round trips, the
  phone gives up on it and asks for a keyframe. A finished keyframe makes everything before it irrelevant.

## Bitrate

Every 200 ms the PC computes loss from the counters in FEEDBACK, and queueing as the highest round trip in
that time above the lowest one of the last 2 to 4 seconds. Loss over fewer than 50 packets is ignored here.

| Condition | Bitrate |
|---|---|
| queueing over 40 ms, or loss over 10 % | × 0.75 |
| loss over 4 % and queueing over 10 ms | × 0.9 |
| loss up to 4 %, queueing under 15 ms, and at least a third of the bitrate in use | × 1.04 (× 1.08 below 15 Mbit/s) |
| the same, but a quiet screen | × 1.08, up to 15 Mbit/s only |
| anything else | unchanged |

It starts at 15 Mbit/s and stays between 1.5 Mbit/s and the phone's limit (40 Mbit/s if none is set).
Parity follows the smoothed loss: none under 0.05 %, then one parity shard for every 10, 5 or 3 data
shards (loss under 1 %, under 4 %, and above).
