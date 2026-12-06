//! H.264 access-unit transport on UDP/47823.
//!
//! Wire format (big-endian, 24-byte header):
//! `u32 stream_id | u32 frame_id | u64 pts_us | u16 fragment_index |
//!  u16 fragment_count | u16 payload_len | u8 flags | u8 version`.
//!
//! The payload is Annex B H.264 split into 1200-byte fragments. Every
//! fragment except the last one is exactly `FRAGMENT_PAYLOAD` bytes.

use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};

use super::VIDEO_PORT;

pub const HEADER_LEN: usize = 24;
pub const FRAGMENT_PAYLOAD: usize = 1200;
pub const MAX_FRAGMENTS: usize = 3500;
pub const MAX_AU: usize = 4 * 1024 * 1024;
pub const FLAG_KEYFRAME: u8 = 1;
pub const VERSION: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    pub stream_id: u32,
    pub frame_id: u32,
    pub pts_us: u64,
    pub fragment_index: u16,
    pub fragment_count: u16,
    pub payload_len: u16,
    pub flags: u8,
    pub version: u8,
}

impl FrameHeader {
    #[allow(dead_code)]
    pub fn is_keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
    }

    pub fn encode(&self, out: &mut [u8; HEADER_LEN]) {
        out[0..4].copy_from_slice(&self.stream_id.to_be_bytes());
        out[4..8].copy_from_slice(&self.frame_id.to_be_bytes());
        out[8..16].copy_from_slice(&self.pts_us.to_be_bytes());
        out[16..18].copy_from_slice(&self.fragment_index.to_be_bytes());
        out[18..20].copy_from_slice(&self.fragment_count.to_be_bytes());
        out[20..22].copy_from_slice(&self.payload_len.to_be_bytes());
        out[22] = self.flags;
        out[23] = self.version;
    }

    #[allow(dead_code)]
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < HEADER_LEN {
            return None;
        }
        Some(Self {
            stream_id: u32::from_be_bytes(data[0..4].try_into().ok()?),
            frame_id: u32::from_be_bytes(data[4..8].try_into().ok()?),
            pts_us: u64::from_be_bytes(data[8..16].try_into().ok()?),
            fragment_index: u16::from_be_bytes(data[16..18].try_into().ok()?),
            fragment_count: u16::from_be_bytes(data[18..20].try_into().ok()?),
            payload_len: u16::from_be_bytes(data[20..22].try_into().ok()?),
            flags: data[22],
            version: data[23],
        })
    }
}

pub struct VideoSender {
    socket: UdpSocket,
    destination: SocketAddr,
}

impl VideoSender {
    /// Binds the fixed source port and sends to the phone's TCP peer address.
    pub fn new(phone_ip: IpAddr, phone_port: u16) -> io::Result<Self> {
        let socket = UdpSocket::bind(("0.0.0.0", VIDEO_PORT))?;
        // A deeper queue absorbs a short Wi-Fi/firewall stall without blocking
        // the capture loop. Failure is not fatal (OS default remains).
        let _ = socket.set_write_timeout(Some(std::time::Duration::from_millis(50)));
        let destination = SocketAddr::new(phone_ip, phone_port);
        Ok(Self {
            socket,
            destination,
        })
    }

    pub fn send_au(
        &self,
        stream_id: u32,
        frame_id: u32,
        pts_us: u64,
        keyframe: bool,
        access_unit: &[u8],
    ) -> io::Result<()> {
        let fragments = fragment_count(access_unit.len())?;
        let mut packet = [0u8; HEADER_LEN + FRAGMENT_PAYLOAD];
        for index in 0..fragments {
            let start = index * FRAGMENT_PAYLOAD;
            let end = (start + FRAGMENT_PAYLOAD).min(access_unit.len());
            let payload = &access_unit[start..end];
            let header = FrameHeader {
                stream_id,
                frame_id,
                pts_us,
                fragment_index: index as u16,
                fragment_count: fragments as u16,
                payload_len: payload.len() as u16,
                flags: if keyframe { FLAG_KEYFRAME } else { 0 },
                version: VERSION,
            };
            header.encode(
                (&mut packet[..HEADER_LEN])
                    .try_into()
                    .expect("fixed header"),
            );
            packet[HEADER_LEN..HEADER_LEN + payload.len()].copy_from_slice(payload);
            self.socket
                .send_to(&packet[..HEADER_LEN + payload.len()], self.destination)?;
        }
        Ok(())
    }
}

pub fn fragment_count(access_unit_len: usize) -> io::Result<usize> {
    if access_unit_len == 0 {
        return Ok(0);
    }
    if access_unit_len > MAX_AU {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "H.264 access unit exceeds 4 MiB",
        ));
    }
    // Header sizes are u16; 4 MiB / 1200 = 3496, below MAX_FRAGMENTS.
    let count = access_unit_len.div_ceil(FRAGMENT_PAYLOAD);
    if count > MAX_FRAGMENTS || count > u16::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "H.264 access unit has too many fragments",
        ));
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip_is_big_endian_and_versioned() {
        let header = FrameHeader {
            stream_id: 0xDEAD_BEEF,
            frame_id: 42,
            pts_us: 1_234_567,
            fragment_index: 3,
            fragment_count: 7,
            payload_len: 1200,
            flags: FLAG_KEYFRAME,
            version: VERSION,
        };
        let mut bytes = [0u8; HEADER_LEN];
        header.encode(&mut bytes);
        assert_eq!(&bytes[0..4], &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(&bytes[8..16], &1_234_567u64.to_be_bytes());
        assert_eq!(FrameHeader::decode(&bytes), Some(header.clone()));
        assert!(header.is_keyframe());
        assert_eq!(FrameHeader::decode(&bytes[..HEADER_LEN - 1]), None);
        assert_eq!(FrameHeader::decode(&bytes).unwrap().version, 1);
    }

    #[test]
    fn fragment_counts_match_protocol_limits() {
        assert_eq!(fragment_count(0).unwrap(), 0);
        assert_eq!(fragment_count(1).unwrap(), 1);
        assert_eq!(fragment_count(FRAGMENT_PAYLOAD).unwrap(), 1);
        assert_eq!(fragment_count(FRAGMENT_PAYLOAD + 1).unwrap(), 2);
        assert_eq!(
            fragment_count(MAX_AU).unwrap(),
            MAX_AU.div_ceil(FRAGMENT_PAYLOAD)
        );
        assert!(fragment_count(MAX_AU + 1).is_err());
    }

    #[test]
    fn fragments_have_expected_payload_sizes() {
        let data = vec![7u8; FRAGMENT_PAYLOAD * 2 + 5];
        let count = fragment_count(data.len()).unwrap();
        assert_eq!(count, 3);
        for index in 0..count {
            let start = index * FRAGMENT_PAYLOAD;
            let end = (start + FRAGMENT_PAYLOAD).min(data.len());
            let len = end - start;
            assert!(len <= FRAGMENT_PAYLOAD);
            if index + 1 < count {
                assert_eq!(len, FRAGMENT_PAYLOAD);
            }
        }
    }
}
