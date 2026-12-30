use sqlx_core::bytes::Buf;

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
use crate::types::{PgRange, Type};
use crate::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres};

/// A list of ranges, for the `multirange` types added in Postgres 14.
///
/// Postgres sorts the ranges, merges those that overlap or touch, and drops empty ones,
/// so a value may not be read back exactly as it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgMultirange<T>(pub Vec<PgRange<T>>);

macro_rules! impl_multirange {
    ($($(#[$cfg:meta])? $ty:ty $(where $tz:ident: $bound:path)? => $multirange:ident, $array:ident;)*) => {$(
        $(#[$cfg])?
        impl$(<$tz: $bound>)? Type<Postgres> for PgMultirange<$ty> {
            fn type_info() -> PgTypeInfo {
                PgTypeInfo::$multirange
            }

            fn compatible(ty: &PgTypeInfo) -> bool {
                ty.try_multirange_element().is_some_and(PgRange::<$ty>::compatible)
            }
        }

        $(#[$cfg])?
        impl$(<$tz: $bound>)? PgHasArrayType for PgMultirange<$ty> {
            fn array_type_info() -> PgTypeInfo {
                PgTypeInfo::$array
            }
        }
    )*};
}

impl_multirange! {
    i32 => INT4_MULTIRANGE, INT4_MULTIRANGE_ARRAY;
    i64 => INT8_MULTIRANGE, INT8_MULTIRANGE_ARRAY;

    #[cfg(feature = "bigdecimal")]
    bigdecimal::BigDecimal => NUM_MULTIRANGE, NUM_MULTIRANGE_ARRAY;
    #[cfg(feature = "rust_decimal")]
    rust_decimal::Decimal => NUM_MULTIRANGE, NUM_MULTIRANGE_ARRAY;

    #[cfg(feature = "chrono")]
    chrono::NaiveDate => DATE_MULTIRANGE, DATE_MULTIRANGE_ARRAY;
    #[cfg(feature = "chrono")]
    chrono::NaiveDateTime => TS_MULTIRANGE, TS_MULTIRANGE_ARRAY;
    #[cfg(feature = "chrono")]
    chrono::DateTime<Tz> where Tz: chrono::TimeZone => TSTZ_MULTIRANGE, TSTZ_MULTIRANGE_ARRAY;

    #[cfg(feature = "time")]
    time::Date => DATE_MULTIRANGE, DATE_MULTIRANGE_ARRAY;
    #[cfg(feature = "time")]
    time::PrimitiveDateTime => TS_MULTIRANGE, TS_MULTIRANGE_ARRAY;
    #[cfg(feature = "time")]
    time::OffsetDateTime => TSTZ_MULTIRANGE, TSTZ_MULTIRANGE_ARRAY;
}

impl<'q, T> Encode<'q, Postgres> for PgMultirange<T>
where
    T: Encode<'q, Postgres>,
{
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // https://github.com/postgres/postgres/blob/REL_14_0/src/backend/utils/adt/multirangetypes.c#L331
        let len = u32::try_from(self.0.len())
            .map_err(|_| format!("too many ranges for a multirange: {}", self.0.len()))?;

        buf.extend_from_slice(&len.to_be_bytes());

        for range in &self.0 {
            buf.encode(range)?;
        }

        Ok(IsNull::No)
    }
}

impl<'r, T> Decode<'r, Postgres> for PgMultirange<T>
where
    T: Type<Postgres> + for<'a> Decode<'a, Postgres>,
{
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        let mut ranges = Vec::new();

        match value.format {
            PgValueFormat::Binary => {
                let Some(range_ty) = value.type_info.try_multirange_element() else {
                    return Err(
                        format!("unexpected non-multirange type {}", value.type_info).into(),
                    );
                };

                let mut buf = value.as_bytes()?;

                for _ in 0..buf.get_u32() {
                    let range = PgValueRef::get(&mut buf, value.format, range_ty.clone())?;
                    ranges.push(PgRange::decode(range)?);
                }
            }

            PgValueFormat::Text => {
                let mut rest = value
                    .as_str()?
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .ok_or("invalid multirange literal")?;

                while !rest.is_empty() {
                    let len = range_len(rest).ok_or("invalid multirange literal")?;

                    ranges.push(PgRange::decode(PgValueRef {
                        value: Some(&rest.as_bytes()[..len]),
                        row: None,
                        type_info: value.type_info.clone(),
                        format: value.format,
                    })?);

                    rest = &rest[len..];

                    if !rest.is_empty() {
                        rest = rest.strip_prefix(',').ok_or("invalid multirange literal")?;
                    }
                }
            }
        }

        Ok(Self(ranges))
    }
}

/// Returns the length of the range literal that `s` starts with.
fn range_len(s: &str) -> Option<usize> {
    if !s.starts_with(['[', '(']) {
        return None;
    }

    let mut in_quotes = false;
    let mut chars = s.char_indices();

    while let Some((i, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '"' => in_quotes = !in_quotes,
            ']' | ')' if !in_quotes => return Some(i + 1),
            _ => {}
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_text(s: &str) -> Result<PgMultirange<String>, BoxDynError> {
        PgMultirange::decode(PgValueRef {
            value: Some(s.as_bytes()),
            row: None,
            type_info: PgTypeInfo::with_name("text_multirange"),
            format: PgValueFormat::Text,
        })
    }

    #[test]
    fn test_text_multirange_decode_quoted_bounds() {
        // `)`, `,`, `"` and `\` are all part of the first bound
        let multirange = decode_text(r#"{["a),""\\","b c"),[d,)}"#).unwrap();

        assert_eq!(
            multirange.0,
            [
                PgRange::from(r#"a),"\"#.to_string().."b c".to_string()),
                PgRange::from("d".to_string()..),
            ]
        );
    }

    #[test]
    fn test_text_multirange_decode_invalid() {
        for s in [
            "",
            "a",
            "[a,b)",
            "{a}",
            "{[a,b)",
            "{[a,b}",
            "{[a,b)[c,d)}",
            r#"{"{[a,b)}"}"#,
        ] {
            assert!(decode_text(s).is_err(), "{s}");
        }
    }
}
