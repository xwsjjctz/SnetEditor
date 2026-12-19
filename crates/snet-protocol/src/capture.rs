use super::{Error, Result};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
};

// The on-disk magic is kept from the original implementation so captures
// recorded before the extraction remain readable. It is not a product name.
const MAGIC: &[u8; 8] = b"PEPSNET1";
const RECORD_HEADER_LEN: usize = 18;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRecord {
    pub observed_millis: i64,
    pub sender: SocketAddrV4,
    pub datagram: Vec<u8>,
}

pub fn write_capture(path: impl AsRef<Path>, records: &[CaptureRecord]) -> Result<()> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(MAGIC);
    for record in records {
        let length = u32::try_from(record.datagram.len())
            .map_err(|_| Error::InvalidArgument("capture datagram is too large".into()))?;
        bytes.extend_from_slice(&record.observed_millis.to_le_bytes());
        bytes.extend_from_slice(&record.sender.ip().octets());
        bytes.extend_from_slice(&record.sender.port().to_le_bytes());
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&record.datagram);
    }
    fs::write(path, bytes)?;
    Ok(())
}

pub fn read_capture(path: impl AsRef<Path>) -> Result<Vec<CaptureRecord>> {
    let bytes = fs::read(path)?;
    if !bytes.starts_with(MAGIC) {
        return Err(Error::InvalidArgument(
            "capture does not start with PEPSNET1".into(),
        ));
    }
    let mut offset = MAGIC.len();
    let mut records = Vec::new();
    while offset < bytes.len() {
        if bytes.len() - offset < RECORD_HEADER_LEN {
            return Err(Error::InvalidArgument(
                "capture has a truncated record header".into(),
            ));
        }
        let observed_millis = i64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
        let ip = Ipv4Addr::new(
            bytes[offset + 8],
            bytes[offset + 9],
            bytes[offset + 10],
            bytes[offset + 11],
        );
        let port = u16::from_le_bytes(bytes[offset + 12..offset + 14].try_into().unwrap());
        let length = u32::from_le_bytes(bytes[offset + 14..offset + 18].try_into().unwrap());
        let length = usize::try_from(length).map_err(|_| Error::LengthOverflow)?;
        offset += RECORD_HEADER_LEN;
        let end = offset.checked_add(length).ok_or(Error::LengthOverflow)?;
        if end > bytes.len() {
            return Err(Error::InvalidArgument(
                "capture has a truncated datagram".into(),
            ));
        }
        records.push(CaptureRecord {
            observed_millis,
            sender: SocketAddrV4::new(ip, port),
            datagram: bytes[offset..end].to_vec(),
        });
        offset = end;
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn capture_round_trip_and_truncation_rejection() {
        let path = std::env::temp_dir().join(format!("snet-capture-{}.snetcap", Uuid::new_v4()));
        let records = vec![CaptureRecord {
            observed_millis: 1234,
            sender: "192.0.2.10:46286".parse().unwrap(),
            datagram: vec![1, 2, 3],
        }];
        write_capture(&path, &records).unwrap();
        assert_eq!(read_capture(&path).unwrap(), records);
        let mut bytes = fs::read(&path).unwrap();
        bytes.pop();
        fs::write(&path, bytes).unwrap();
        assert!(read_capture(&path).is_err());
        fs::remove_file(path).unwrap();
    }
}
