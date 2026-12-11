use super::crc32;
use crate::{Error, Result};

pub(crate) fn append_u16(bytes: &mut Vec<u8>, value: u16) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn append_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn append_u64(bytes: &mut Vec<u8>, value: u64) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn append_crc(bytes: &mut Vec<u8>) {
    let checksum = crc32(bytes);
    append_u32(bytes, checksum);
}

pub(crate) fn append_label(bytes: &mut Vec<u8>, value: &str) -> Result<()> {
    let length = u8::try_from(value.len()).map_err(|_| Error::limit("label exceeds wire limit"))?;
    bytes.push(length);
    bytes.extend_from_slice(value.as_bytes());
    Ok(())
}

/// Splits a section into its payload and trailing little-endian CRC without
/// verifying the CRC. Callers that parse structurally before deciding which
/// checks to enforce use this together with their own verification boundary.
pub(crate) fn split_checksum<'a>(bytes: &'a [u8], field: &str) -> Result<(&'a [u8], u32)> {
    let cutoff = bytes
        .len()
        .checked_sub(4)
        .ok_or_else(|| Error::format(format!("missing {field} checksum")))?;
    let (payload, crc) = bytes.split_at(cutoff);
    let expected = u32::from_le_bytes(crc.try_into().expect("exact checksum width"));
    Ok((payload, expected))
}

pub(crate) fn checked_payload<'a>(bytes: &'a [u8], field: &str) -> Result<&'a [u8]> {
    let (payload, expected) = split_checksum(bytes, field)?;
    if crc32(payload) != expected {
        return Err(Error::format(format!("{field} checksum mismatch")));
    }
    Ok(payload)
}

pub(crate) struct Wire<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Wire<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    pub(crate) fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or_else(|| Error::format("wire field length overflow"))?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| Error::format(format!("truncated wire field at byte {}", self.offset)))?;
        self.offset = end;
        Ok(bytes)
    }

    pub(crate) fn expect(&mut self, value: &[u8], field: &str) -> Result<()> {
        if self.take(value.len())? != value {
            return Err(Error::format(format!("{field} marker mismatch")));
        }
        Ok(())
    }

    pub(crate) fn u16(&mut self) -> Result<u16> {
        let bytes = self.take(2)?.try_into().expect("exact field width");
        Ok(u16::from_le_bytes(bytes))
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?.try_into().expect("exact field width");
        Ok(u32::from_le_bytes(bytes))
    }

    pub(crate) fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?.try_into().expect("exact field width");
        Ok(u64::from_le_bytes(bytes))
    }

    pub(crate) fn label(&mut self) -> Result<String> {
        let length = usize::from(self.take(1)?[0]);
        let bytes = self.take(length)?;
        let text = std::str::from_utf8(bytes).map_err(|_| Error::format("label is not UTF-8"))?;
        Ok(text.to_owned())
    }

    pub(crate) fn finish(self, field: &str) -> Result<()> {
        if self.offset != self.bytes.len() {
            return Err(Error::format(format!("unexpected bytes after {field}")));
        }
        Ok(())
    }
}
