use crate::{Error, Result};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackedBits {
    pub bytes: Vec<u8>,
    pub bits: u32,
}

#[derive(Debug, Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    bits: u32,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&mut self, value: bool) -> Result<()> {
        let byte = (self.bits / 8) as usize;
        let shift = self.bits % 8;
        let next = self.bits.checked_add(1).ok_or_else(|| Error::limit("bit address overflow"))?;
        if shift == 0 {
            self.bytes.push(0);
        }
        if value {
            self.bytes[byte] |= 1 << shift;
        }
        self.bits = next;
        Ok(())
    }

    pub fn word(&mut self, value: u64, bits: u32) -> Result<()> {
        if bits > 64 || (bits < 64 && value >= (1u64 << bits)) {
            return Err(Error::invalid("bit value does not fit its declared width"));
        }
        for shift in (0..bits).rev() {
            self.put((value >> shift) & 1 != 0)?;
        }
        Ok(())
    }

    pub fn positive(&mut self, value: u64) -> Result<()> {
        if value == 0 {
            return Err(Error::invalid("positive run code cannot encode zero"));
        }
        let width = 64 - value.leading_zeros();
        for _ in 1..width {
            self.put(false)?;
        }
        self.word(value, width)
    }

    pub fn position(&self) -> u32 {
        self.bits
    }

    pub fn finish(self) -> PackedBits {
        PackedBits { bytes: self.bytes, bits: self.bits }
    }
}

#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    bytes: &'a [u8],
    bits: u32,
    used: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(bytes: &'a [u8], bits: u32) -> Result<Self> {
        if bytes.len() != bits.div_ceil(8) as usize {
            return Err(Error::format("bit window byte length differs from bit count"));
        }
        if let Some(&last) = bytes.last() {
            let used = bits % 8;
            if used != 0 && last >> used != 0 {
                return Err(Error::format("nonzero unused bits in lane window"));
            }
        }
        Ok(Self { bytes, bits, used: 0 })
    }

    pub fn get(&mut self) -> Result<bool> {
        if self.used == self.bits {
            return Err(Error::format(format!("bit window exhausted at bit {}", self.used)));
        }
        let byte = self.bytes[(self.used / 8) as usize];
        let shift = self.used % 8;
        self.used += 1;
        Ok(byte & (1 << shift) != 0)
    }

    pub fn word(&mut self, bits: u32) -> Result<u64> {
        if bits > 64 || bits > self.remaining() {
            return Err(Error::format("bit word crosses end of lane window"));
        }
        let mut value = 0;
        for _ in 0..bits {
            value = (value << 1) | self.get()? as u64;
        }
        Ok(value)
    }

    pub fn positive(&mut self) -> Result<u64> {
        let mut zeros = 0;
        while !self.get()? {
            zeros += 1;
            if zeros >= 64 {
                return Err(Error::format("run code is wider than a tick"));
            }
        }
        Ok((1u64 << zeros) | self.word(zeros)?)
    }

    pub fn consumed(&self) -> u32 {
        self.used
    }

    pub fn position(&self) -> u32 {
        self.used
    }

    /// Advances to an absolute bit position inside the window without reading.
    pub fn skip(&mut self, position: u32) -> Result<()> {
        if position > self.bits || position < self.used {
            return Err(Error::format("bit skip is outside the remaining window"));
        }
        self.used = position;
        Ok(())
    }

    pub fn remaining(&self) -> u32 {
        self.bits - self.used
    }

    pub fn finish(self) -> Result<()> {
        if self.remaining() != 0 {
            return Err(Error::format("lane has bits after its final run"));
        }
        Ok(())
    }
}
