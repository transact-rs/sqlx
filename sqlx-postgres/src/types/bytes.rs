use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
use crate::types::Type;
use crate::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres};

impl PgHasArrayType for u8 {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::BYTEA
    }
}

impl PgHasArrayType for &'_ [u8] {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::BYTEA_ARRAY
    }
}

impl PgHasArrayType for Box<[u8]> {
    fn array_type_info() -> PgTypeInfo {
        <[&[u8]] as Type<Postgres>>::type_info()
    }
}

impl PgHasArrayType for Vec<u8> {
    fn array_type_info() -> PgTypeInfo {
        <[&[u8]] as Type<Postgres>>::type_info()
    }
}

impl<const N: usize> PgHasArrayType for [u8; N] {
    fn array_type_info() -> PgTypeInfo {
        <[&[u8]] as Type<Postgres>>::type_info()
    }
}

impl Encode<'_, Postgres> for &'_ [u8] {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(self);

        Ok(IsNull::No)
    }
}

impl Encode<'_, Postgres> for Vec<u8> {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <&[u8] as Encode<Postgres>>::encode(self, buf)
    }
}

impl<const N: usize> Encode<'_, Postgres> for [u8; N] {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <&[u8] as Encode<Postgres>>::encode(self.as_slice(), buf)
    }
}

impl<'r> Decode<'r, Postgres> for &'r [u8] {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => value.as_bytes(),
            PgValueFormat::Text => {
                Err("unsupported decode to `&[u8]` of BYTEA in a simple query; use a prepared query or decode to `Vec<u8>`".into())
            }
        }
    }
}

fn text_hex_decode_input(value: PgValueRef<'_>) -> Result<&[u8], BoxDynError> {
    // BYTEA is formatted as \x followed by hex characters
    value
        .as_bytes()?
        .strip_prefix(b"\\x")
        .ok_or("text does not start with \\x")
        .map_err(Into::into)
}

impl Decode<'_, Postgres> for Vec<u8> {
    fn decode(value: PgValueRef<'_>) -> Result<Self, BoxDynError> {
        Ok(match value.format() {
            PgValueFormat::Binary => value.as_bytes()?.to_owned(),
            PgValueFormat::Text => base16ct::mixed::decode_vec(text_hex_decode_input(value)?)?,
        })
    }
}

impl<const N: usize> Decode<'_, Postgres> for [u8; N] {
    fn decode(value: PgValueRef<'_>) -> Result<Self, BoxDynError> {
        let mut bytes = [0u8; N];
        match value.format() {
            PgValueFormat::Binary => {
                bytes = value.as_bytes()?.try_into()?;
            }
            PgValueFormat::Text => {
                let input = text_hex_decode_input(value)?;
                if base16ct::decoded_len(input)? != N {
                    return Err(base16ct::Error::InvalidLength.into());
                }
                base16ct::mixed::decode(input, &mut bytes)?;
            }
        };
        Ok(bytes)
    }
}

forward_encode_impl!(Arc<[u8]>, &[u8], Postgres);
forward_encode_impl!(Rc<[u8]>, &[u8], Postgres);
forward_encode_impl!(Box<[u8]>, &[u8], Postgres);
forward_encode_impl!(Cow<'_, [u8]>, &[u8], Postgres);

#[cfg(test)]
mod tests {
    use super::*;

    fn text_bytea(value: &[u8]) -> PgValueRef<'_> {
        PgValueRef {
            value: Some(value),
            row: None,
            type_info: PgTypeInfo::BYTEA,
            format: PgValueFormat::Text,
        }
    }

    #[test]
    fn text_bytea_decodes_mixed_case_and_rejects_malformed_hex() {
        let value = text_bytea(br"\xAb00");
        assert_eq!(
            <Vec<u8> as Decode<Postgres>>::decode(value.clone()).unwrap(),
            [0xab, 0]
        );
        assert_eq!(
            <[u8; 2] as Decode<Postgres>>::decode(value).unwrap(),
            [0xab, 0]
        );

        for input in [
            br"\x0xab".as_slice(),
            br"\x0Xab",
            br"\xabc",
            br"\xag",
            b"abcd",
        ] {
            let value = text_bytea(input);
            assert!(<Vec<u8> as Decode<Postgres>>::decode(value.clone()).is_err());
            assert!(<[u8; 2] as Decode<Postgres>>::decode(value).is_err());
        }
    }

    #[test]
    fn fixed_size_text_bytea_requires_exact_length() {
        for input in [br"\xab".as_slice(), br"\xab0001"] {
            assert!(<[u8; 2] as Decode<Postgres>>::decode(text_bytea(input)).is_err());
        }
        assert_eq!(
            <[u8; 0] as Decode<Postgres>>::decode(text_bytea(br"\x")).unwrap(),
            [0u8; 0]
        );
    }
}
