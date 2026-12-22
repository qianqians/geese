//! 有界的 Thrift Compact Protocol 读取器（仅用于 gate 客户端入站反序列化）。
//!
//! 为什么不用 thrift 0.17 自带的 `TCompactInputProtocol`：
//!   - `read_bytes()` 先读一个不可信的 `u32` 长度，再 `vec![0u8; len as usize]`，
//!     **在检查剩余字节之前就分配**。客户端发一个十几字节的包（`sdk_uuid` 长度写成
//!     0xFFFFFFFF）就能让 gate 进程直接 OOM abort，且不需要登录；
//!   - 生成的代码读 list/set/map 时会 `Vec::with_capacity(size as usize)`，同样可能被
//!     一个很大的集合长度打到 OOM。
//!
//! 这里在固定字节切片上按字节读取，并在**分配/交给生成代码之前**做边界检查：
//!   · bytes/string：长度必须 <= 剩余字节数；
//!   · list/set：元素数必须 <= 剩余字节数，且 <= MAX_COLLECTION_ELEMENTS；
//!   · map：条目数 * 2 必须 <= 剩余字节数（每个 key/value 至少占 1 字节），且 <= 上限；
//!   · 所有读取越界都返回 `Protocol(InvalidData)`，不会分配与包长无关的大内存。
//! 编码格式与 `thrift::protocol::TCompactInputProtocol` 保持一致（未修改线协议）。

use std::convert::TryFrom;

use thrift::protocol::{
    TFieldIdentifier, TInputProtocol, TListIdentifier, TMapIdentifier, TMessageIdentifier,
    TMessageType, TSetIdentifier, TStructIdentifier, TType,
};
use thrift::{Error, ProtocolError, ProtocolErrorKind};

const COMPACT_PROTOCOL_ID: u8 = 0x82;
const COMPACT_VERSION: u8 = 0x01;
const COMPACT_VERSION_MASK: u8 = 0x1F;

/// 集合元素数量硬上限：GateClientService 的合法消息集合都很小（conn 列表等），
/// 这个上限只用于挡住畸形包里的超大计数（避免 `with_capacity` 直接 OOM）。
const MAX_COLLECTION_ELEMENTS: usize = 65_536;

/// 从字节切片读取 compact protocol 的有界协议实现。
pub struct BoundedCompactInputProtocol<'a> {
    data: &'a [u8],
    pos: usize,
    last_read_field_id: i16,
    read_field_id_stack: Vec<i16>,
    pending_read_bool_value: Option<bool>,
}

impl<'a> BoundedCompactInputProtocol<'a> {
    pub fn new(data: &'a [u8]) -> BoundedCompactInputProtocol<'a> {
        BoundedCompactInputProtocol {
            data,
            pos: 0,
            last_read_field_id: 0,
            read_field_id_stack: Vec::new(),
            pending_read_bool_value: None,
        }
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn err(&self, msg: impl Into<String>) -> Error {
        Error::Protocol(ProtocolError {
            kind: ProtocolErrorKind::InvalidData,
            message: msg.into(),
        })
    }

    fn read_exact_slice(&mut self, len: usize) -> thrift::Result<&'a [u8]> {
        if len > self.remaining() {
            return Err(self.err(format!(
                "compact read out of bounds: need {} bytes, remaining {}",
                len,
                self.remaining()
            )));
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.data[start..self.pos])
    }

    /// 无符号 varint（最多 `max_bytes` 字节；超过后仍带 MSB 视为非法）。
    fn read_uvarint(&mut self, max_bytes: usize) -> thrift::Result<u64> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        for _ in 0..max_bytes {
            let b = self.read_byte()?;
            if shift < 64 {
                result |= ((b & 0x7F) as u64) << shift;
            }
            if (b & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(self.err("unterminated varint"))
    }

    fn read_u32_varint(&mut self) -> thrift::Result<u32> {
        Ok(self.read_uvarint(5)? as u32)
    }

    fn read_i16_varint(&mut self) -> thrift::Result<i16> {
        Ok(zigzag_decode(self.read_uvarint(3)?) as i16)
    }

    fn read_i32_varint(&mut self) -> thrift::Result<i32> {
        Ok(zigzag_decode(self.read_uvarint(5)?) as i32)
    }

    fn read_i64_varint(&mut self) -> thrift::Result<i64> {
        Ok(zigzag_decode(self.read_uvarint(10)?))
    }

    fn read_list_set_begin(&mut self) -> thrift::Result<(TType, i32)> {
        let header = self.read_byte()?;
        let element_type = collection_u8_to_type(header & 0x0F)?;
        let possible_element_count = (header & 0xF0) >> 4;
        let element_count: u32 = if possible_element_count != 15 {
            possible_element_count as u32
        } else {
            self.read_u32_varint()?
        };

        // 先校验再交给生成代码（避免 `Vec::with_capacity(size)` 直接分配几个 GB）。
        let count = element_count as usize;
        if count > MAX_COLLECTION_ELEMENTS {
            return Err(self.err(format!(
                "compact collection too large: {} (max {})",
                count, MAX_COLLECTION_ELEMENTS
            )));
        }
        if count > self.remaining() {
            return Err(self.err(format!(
                "compact collection length {} exceeds remaining bytes {}",
                count,
                self.remaining()
            )));
        }
        if count > i32::MAX as usize {
            return Err(self.err("compact collection length overflows i32"));
        }
        Ok((element_type, count as i32))
    }
}

impl<'a> TInputProtocol for BoundedCompactInputProtocol<'a> {
    fn read_message_begin(&mut self) -> thrift::Result<TMessageIdentifier> {
        let compact_id = self.read_byte()?;
        if compact_id != COMPACT_PROTOCOL_ID {
            return Err(Error::Protocol(ProtocolError {
                kind: ProtocolErrorKind::BadVersion,
                message: format!("invalid compact protocol header {:?}", compact_id),
            }));
        }

        let type_and_byte = self.read_byte()?;
        let received_version = type_and_byte & COMPACT_VERSION_MASK;
        if received_version != COMPACT_VERSION {
            return Err(Error::Protocol(ProtocolError {
                kind: ProtocolErrorKind::BadVersion,
                message: format!(
                    "cannot process compact protocol version {:?}",
                    received_version
                ),
            }));
        }

        let message_type = TMessageType::try_from(type_and_byte >> 5)?;
        let sequence_number = self.read_u32_varint()? as i32;
        let service_call_name = self.read_string()?;
        self.last_read_field_id = 0;
        Ok(TMessageIdentifier::new(
            service_call_name,
            message_type,
            sequence_number,
        ))
    }

    fn read_message_end(&mut self) -> thrift::Result<()> {
        Ok(())
    }

    fn read_struct_begin(&mut self) -> thrift::Result<Option<TStructIdentifier>> {
        self.read_field_id_stack.push(self.last_read_field_id);
        self.last_read_field_id = 0;
        Ok(None)
    }

    fn read_struct_end(&mut self) -> thrift::Result<()> {
        self.last_read_field_id = self
            .read_field_id_stack
            .pop()
            .ok_or_else(|| self.err("compact struct_end without matching struct_begin"))?;
        Ok(())
    }

    fn read_field_begin(&mut self) -> thrift::Result<TFieldIdentifier> {
        let field_type = self.read_byte()?;
        let field_delta = (field_type & 0xF0) >> 4;
        let field_type = match field_type & 0x0F {
            0x01 => {
                self.pending_read_bool_value = Some(true);
                Ok(TType::Bool)
            }
            0x02 => {
                self.pending_read_bool_value = Some(false);
                Ok(TType::Bool)
            }
            ttu8 => u8_to_type(ttu8),
        }?;

        match field_type {
            TType::Stop => Ok(TFieldIdentifier::new::<Option<String>, String, Option<i16>>(
                None,
                TType::Stop,
                None,
            )),
            _ => {
                if field_delta != 0 {
                    self.last_read_field_id = self.last_read_field_id.wrapping_add(field_delta as i16);
                } else {
                    self.last_read_field_id = self.read_i16_varint()?;
                }
                Ok(TFieldIdentifier {
                    name: None,
                    field_type,
                    id: Some(self.last_read_field_id),
                })
            }
        }
    }

    fn read_field_end(&mut self) -> thrift::Result<()> {
        Ok(())
    }

    fn read_bool(&mut self) -> thrift::Result<bool> {
        match self.pending_read_bool_value.take() {
            Some(b) => Ok(b),
            None => match self.read_byte()? {
                0x01 => Ok(true),
                0x02 => Ok(false),
                unkn => Err(self.err(format!("cannot convert {} into bool", unkn))),
            },
        }
    }

    fn read_bytes(&mut self) -> thrift::Result<Vec<u8>> {
        let len = self.read_u32_varint()? as usize;
        // 关键：先校验长度 <= 实际剩余字节，再分配 / 拷贝。
        let slice = self.read_exact_slice(len)?;
        Ok(slice.to_vec())
    }

    fn read_i8(&mut self) -> thrift::Result<i8> {
        Ok(self.read_byte()? as i8)
    }

    fn read_i16(&mut self) -> thrift::Result<i16> {
        self.read_i16_varint()
    }

    fn read_i32(&mut self) -> thrift::Result<i32> {
        self.read_i32_varint()
    }

    fn read_i64(&mut self) -> thrift::Result<i64> {
        self.read_i64_varint()
    }

    fn read_double(&mut self) -> thrift::Result<f64> {
        let slice = self.read_exact_slice(8)?;
        let mut buf = [0u8; 8];
        buf.copy_from_slice(slice);
        Ok(f64::from_le_bytes(buf))
    }

    fn read_string(&mut self) -> thrift::Result<String> {
        let bytes = self.read_bytes()?;
        String::from_utf8(bytes).map_err(From::from)
    }

    fn read_list_begin(&mut self) -> thrift::Result<TListIdentifier> {
        let (element_type, element_count) = self.read_list_set_begin()?;
        Ok(TListIdentifier::new(element_type, element_count))
    }

    fn read_list_end(&mut self) -> thrift::Result<()> {
        Ok(())
    }

    fn read_set_begin(&mut self) -> thrift::Result<TSetIdentifier> {
        let (element_type, element_count) = self.read_list_set_begin()?;
        Ok(TSetIdentifier::new(element_type, element_count))
    }

    fn read_set_end(&mut self) -> thrift::Result<()> {
        Ok(())
    }

    fn read_map_begin(&mut self) -> thrift::Result<TMapIdentifier> {
        let element_count = self.read_u32_varint()? as usize;
        if element_count == 0 {
            return Ok(TMapIdentifier::new(None, None, 0));
        }
        if element_count > MAX_COLLECTION_ELEMENTS {
            return Err(self.err(format!(
                "compact map too large: {} (max {})",
                element_count, MAX_COLLECTION_ELEMENTS
            )));
        }
        // 每个 key/value 至少占 1 字节
        if element_count.saturating_mul(2) > self.remaining() {
            return Err(self.err(format!(
                "compact map length {} exceeds remaining bytes {}",
                element_count,
                self.remaining()
            )));
        }
        if element_count > i32::MAX as usize {
            return Err(self.err("compact map length overflows i32"));
        }
        let type_header = self.read_byte()?;
        let key_type = collection_u8_to_type((type_header & 0xF0) >> 4)?;
        let val_type = collection_u8_to_type(type_header & 0x0F)?;
        Ok(TMapIdentifier::new(
            key_type,
            val_type,
            element_count as i32,
        ))
    }

    fn read_map_end(&mut self) -> thrift::Result<()> {
        Ok(())
    }

    fn read_byte(&mut self) -> thrift::Result<u8> {
        let slice = self.read_exact_slice(1)?;
        Ok(slice[0])
    }
}

#[inline]
fn zigzag_decode(from: u64) -> i64 {
    ((from >> 1) ^ (-((from & 1) as i64)) as u64) as i64
}

fn collection_u8_to_type(b: u8) -> thrift::Result<TType> {
    match b {
        0x01 => Ok(TType::Bool),
        o => u8_to_type(o),
    }
}

fn u8_to_type(b: u8) -> thrift::Result<TType> {
    match b {
        0x00 => Ok(TType::Stop),
        0x03 => Ok(TType::I08),
        0x04 => Ok(TType::I16),
        0x05 => Ok(TType::I32),
        0x06 => Ok(TType::I64),
        0x07 => Ok(TType::Double),
        0x08 => Ok(TType::String),
        0x09 => Ok(TType::List),
        0x0A => Ok(TType::Set),
        0x0B => Ok(TType::Map),
        0x0C => Ok(TType::Struct),
        unkn => Err(Error::Protocol(ProtocolError {
            kind: ProtocolErrorKind::InvalidData,
            message: format!("cannot convert {} into TType", unkn),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_huge_bytes_length_without_allocating() {
        // u32 varint 0xFFFFFFFF（5 字节），后面没有任何数据
        let buf = [0xFFu8, 0xFF, 0xFF, 0xFF, 0x0F];
        let mut p = BoundedCompactInputProtocol::new(&buf);
        let err = p.read_bytes().expect_err("超大 bytes 长度必须被拒绝");
        let _ = err;
    }

    #[test]
    fn rejects_huge_string_length() {
        // length = 0xFFFF_FFFF，内容缺失
        let buf = [0xFFu8, 0xFF, 0xFF, 0xFF, 0x0F, b'a'];
        let mut p = BoundedCompactInputProtocol::new(&buf);
        assert!(p.read_string().is_err());
    }

    #[test]
    fn rejects_huge_list_count_before_with_capacity() {
        // list header: type=I32(0x05)，高 4 位=0xF -> count 跟 varint
        let buf = [0xF5u8, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F];
        let mut p = BoundedCompactInputProtocol::new(&buf);
        let err = p.read_list_begin().expect_err("超大 list 计数必须被拒绝");
        let _ = err;
    }

    #[test]
    fn rejects_list_count_larger_than_remaining_bytes() {
        // count = 100，但只剩 2 字节
        let buf = [0xF5u8, 100u8, 0x00, 0x00];
        let mut p = BoundedCompactInputProtocol::new(&buf);
        let err = p.read_list_begin().expect_err("list 计数超过剩余字节必须被拒绝");
        let _ = err;
    }

    #[test]
    fn rejects_huge_map_count() {
        let buf = [0xFFu8, 0xFF, 0xFF, 0xFF, 0x0F];
        let mut p = BoundedCompactInputProtocol::new(&buf);
        assert!(p.read_map_begin().is_err());
    }

    #[test]
    fn reads_normal_values_like_thrift_compact() {
        // struct begin -> field 1 (string "abc") -> field 2 (bytes [1,2]) -> stop
        let mut buf: Vec<u8> = Vec::new();
        buf.push(0x1C); // GateClientService field 1 (struct, delta 1)
        buf.push(0x18); // Login field 1 (string, delta 1)
        buf.push(3);
        buf.extend_from_slice(b"abc");
        buf.push(0x18); // Login field 2 (bytes, delta 1)
        buf.push(2);
        buf.extend_from_slice(&[1u8, 2u8]);
        buf.push(0x00); // stop Login
        buf.push(0x00); // stop GateClientService

        let mut p = BoundedCompactInputProtocol::new(&buf);
        p.read_struct_begin().unwrap();
        let f1 = p.read_field_begin().unwrap();
        assert_eq!(f1.field_type, TType::Struct);
        assert_eq!(f1.id, Some(1));
        p.read_struct_begin().unwrap();
        let f2 = p.read_field_begin().unwrap();
        assert_eq!(f2.field_type, TType::String);
        assert_eq!(p.read_string().unwrap(), "abc");
        p.read_field_end().unwrap();
        let f3 = p.read_field_begin().unwrap();
        assert_eq!(f3.field_type, TType::String);
        assert_eq!(p.read_bytes().unwrap(), vec![1u8, 2u8]);
        p.read_field_end().unwrap();
        let stop = p.read_field_begin().unwrap();
        assert_eq!(stop.field_type, TType::Stop);
        p.read_struct_end().unwrap();
        let stop2 = p.read_field_begin().unwrap();
        assert_eq!(stop2.field_type, TType::Stop);
        p.read_struct_end().unwrap();
    }
}
