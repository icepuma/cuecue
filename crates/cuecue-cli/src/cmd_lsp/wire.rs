//! Binary messages from unstable/lspaux/protocol. All lengths are big-endian
//! byte counts. Never allocate from an unchecked count supplied by a peer.
use super::snapshot::Snapshot;

pub(super) enum Message {
    Changed,
    Result(String, Vec<ValidationError>),
    Finished(String),
}

pub(super) struct ValidationError {
    pub message: String,
    pub coordinates: Vec<(String, usize)>,
}

pub(super) fn encode(id: &str, snapshot: &mut Snapshot) -> Option<Vec<u8>> {
    let mut header = vec![2];
    for s in [id, &snapshot.repo, &snapshot.commit] {
        header.extend(u32::try_from(s.len()).ok()?.to_be_bytes());
        header.extend(s.as_bytes());
    }
    let mut data = std::mem::take(&mut snapshot.zip);
    let len = data.len();
    header.extend(u32::try_from(len).ok()?.to_be_bytes());
    // Reuse the compressed buffer instead of copying a second archive.
    data.resize(len + header.len(), 0);
    data.copy_within(..len, header.len());
    data[..header.len()].copy_from_slice(&header);
    Some(data)
}

fn number(bytes: &mut &[u8]) -> Option<usize> {
    Some(u32::from_be_bytes(bytes.split_off(..4)?.try_into().ok()?) as usize)
}

fn string(bytes: &mut &[u8]) -> Option<String> {
    let n = number(bytes)?;
    Some(std::str::from_utf8(bytes.split_off(..n)?).ok()?.to_owned())
}

pub(super) fn decode(mut bytes: &[u8]) -> Option<Message> {
    let msg = match bytes.split_off_first()? {
        1 => Message::Changed,
        3 => {
            let id = string(&mut bytes)?;
            let mut errors = Vec::new();
            for _ in 0..number(&mut bytes)? {
                let message = string(&mut bytes)?;
                let mut coordinates = Vec::new();
                for _ in 0..number(&mut bytes)? {
                    coordinates.push((string(&mut bytes)?, number(&mut bytes)?));
                }
                errors.push(ValidationError {
                    message,
                    coordinates,
                });
            }
            Message::Result(id, errors)
        }
        4 => Message::Finished(string(&mut bytes)?),
        _ => return None,
    };
    bytes.is_empty().then_some(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_frames() {
        assert!(matches!(decode(&[1]), Some(Message::Changed)));
        let reply = b"\x03\0\0\0\x01a\0\0\0\x01\0\0\0\x01E\0\0\0\x01\0\0\0\x01x\0\0\0\x05";
        assert!(
            matches!(decode(reply), Some(Message::Result(id,errs)) if id=="a" && errs[0].coordinates[0]==("x".into(),5))
        );
        for i in 0..reply.len() {
            assert!(decode(&reply[..i]).is_none());
        }
        for invalid in [
            &[1, 0][..],
            &[3, 255, 255, 255, 255],
            &[4, 0, 0, 0, 0, 0],
            &[2],
            &[0],
        ] {
            assert!(decode(invalid).is_none());
        }
    }
}
