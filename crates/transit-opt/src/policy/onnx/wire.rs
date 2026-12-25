//! The binary format of protocol buffers (<https://protobuf.dev/programming-guides/encoding/>).

use crate::config::OptError;
use crate::policy::invalid;

/// Content of a field. Eight-byte numbers do not occur in the messages that are read here.
pub(super) enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed32([u8; 4]),
    Fixed64,
}

/// Goes through the fields of a message and returns their numbers and values.
pub(super) struct Fields<'a> {
    rest: &'a [u8],
}

impl<'a> Fields<'a> {
    pub(super) fn of(message: &'a [u8]) -> Self {
        Self { rest: message }
    }

    fn read(&mut self) -> Result<(u64, Value<'a>), OptError> {
        let tag = read_varint(&mut self.rest)?;
        let value = match tag & 7 {
            0 => Value::Varint(read_varint(&mut self.rest)?),
            1 => self.take(8).map(|_| Value::Fixed64)?,
            2 => {
                let length = read_varint(&mut self.rest)?;
                Value::Bytes(self.take(usize::try_from(length).unwrap_or(usize::MAX))?)
            }
            5 => {
                let bytes = self.take(4)?;
                Value::Fixed32([bytes[0], bytes[1], bytes[2], bytes[3]])
            }
            other => return Err(invalid(format!("unknown field type {other} in ONNX file"))),
        };
        Ok((tag >> 3, value))
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], OptError> {
        let (taken, rest) = self
            .rest
            .split_at_checked(length)
            .ok_or_else(|| invalid("ONNX file is cut off"))?;
        self.rest = rest;
        Ok(taken)
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = Result<(u64, Value<'a>), OptError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let field = self.read();
        if field.is_err() {
            self.rest = &[];
        }
        Some(field)
    }
}

/// Reads a number of variable length from the start of `bytes` and removes it there.
pub(super) fn read_varint(bytes: &mut &[u8]) -> Result<u64, OptError> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes
            .split_first()
            .ok_or_else(|| invalid("ONNX file is cut off"))?;
        *bytes = rest;
        let bits = u64::from(byte & 0x7F);
        if bits << shift >> shift != bits {
            break;
        }
        value |= bits << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(invalid("number in ONNX file exceeds 64 bits"))
}

pub(super) fn text(bytes: &[u8]) -> Result<String, OptError> {
    let text = std::str::from_utf8(bytes);
    text.map(str::to_owned)
        .map_err(|_| invalid("name in ONNX file is not valid UTF-8"))
}
