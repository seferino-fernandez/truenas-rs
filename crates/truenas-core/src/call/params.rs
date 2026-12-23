//! Preserve the difference between an omitted positional `None` and an explicit
//! JSON null. Converting the whole tuple with `to_value` erases that difference.

use serde::ser::{Serialize, SerializeSeq, SerializeTuple, SerializeTupleStruct, Serializer};
use serde_json::{Result, Value, value::Serializer as Json};

pub(super) fn positional(input: impl Serialize) -> Option<Value> {
    input.serialize(Position::Root).ok().filter(Value::is_array)
}

enum Position<'a> {
    Root,
    Argument { omitted: &'a mut bool },
}

// JSON owns all ordinary scalar and compound encodings. Only units, options
// and positional sequences need access to their position in the request.
macro_rules! forward_json {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $output:ty;)*) => {$(
        fn $name(self, $($arg: $ty),*) -> Result<$output> {
            Json.$name($($arg),*)
        }
    )*};
}

impl Serializer for Position<'_> {
    type Ok = Value;
    type Error = serde_json::Error;
    type SerializeSeq = Arguments;
    type SerializeTuple = Arguments;
    type SerializeTupleStruct = Arguments;
    type SerializeTupleVariant = <Json as Serializer>::SerializeTupleVariant;
    type SerializeStructVariant = <Json as Serializer>::SerializeStructVariant;
    type SerializeStruct = <Json as Serializer>::SerializeStruct;
    type SerializeMap = <Json as Serializer>::SerializeMap;

    forward_json! {
        serialize_bool(v: bool) -> Value;
        serialize_i8(v: i8) -> Value;
        serialize_i16(v: i16) -> Value;
        serialize_i32(v: i32) -> Value;
        serialize_i64(v: i64) -> Value;
        serialize_i128(v: i128) -> Value;
        serialize_u8(v: u8) -> Value;
        serialize_u16(v: u16) -> Value;
        serialize_u32(v: u32) -> Value;
        serialize_u64(v: u64) -> Value;
        serialize_u128(v: u128) -> Value;
        serialize_f32(v: f32) -> Value;
        serialize_f64(v: f64) -> Value;
        serialize_char(v: char) -> Value;
        serialize_str(v: &str) -> Value;
        serialize_bytes(v: &[u8]) -> Value;
        serialize_unit_variant(name: &'static str, index: u32, variant: &'static str) -> Value;
        serialize_unit_struct(name: &'static str) -> Value;
        serialize_map(len: Option<usize>) -> Self::SerializeMap;
        serialize_struct(name: &'static str, len: usize) -> Self::SerializeStruct;
        serialize_struct_variant(name: &'static str, index: u32, variant: &'static str, len: usize) -> Self::SerializeStructVariant;
        serialize_tuple_variant(name: &'static str, index: u32, variant: &'static str, len: usize) -> Self::SerializeTupleVariant;
    }

    fn serialize_unit(self) -> Result<Value> {
        match self {
            Self::Root => Ok(Value::Array(Vec::new())),
            Self::Argument { .. } => Json.serialize_unit(),
        }
    }

    fn serialize_none(self) -> Result<Value> {
        if let Self::Argument { omitted } = self {
            *omitted = true;
        }
        Json.serialize_none()
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Value> {
        match self {
            Self::Root => value.serialize(self),
            Self::Argument { .. } => value.serialize(Json),
        }
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Value> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Value> {
        Json.serialize_newtype_variant(name, index, variant, value)
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Arguments> {
        Ok(Arguments {
            positional: matches!(self, Self::Root),
            values: Vec::new(),
            keep: 0,
        })
    }

    fn serialize_tuple(self, len: usize) -> Result<Arguments> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(self, _: &'static str, len: usize) -> Result<Arguments> {
        self.serialize_seq(Some(len))
    }
}

struct Arguments {
    positional: bool,
    values: Vec<Value>,
    keep: usize,
}

impl SerializeSeq for Arguments {
    type Ok = Value;
    type Error = serde_json::Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let mut omitted = false;
        let item = if self.positional {
            value.serialize(Position::Argument {
                omitted: &mut omitted,
            })?
        } else {
            value.serialize(Json)?
        };
        self.values.push(item);
        if !omitted {
            self.keep = self.values.len();
        }
        Ok(())
    }

    fn end(mut self) -> Result<Value> {
        self.values.truncate(self.keep);
        Ok(Value::Array(self.values))
    }
}

macro_rules! positional_tuple {
    ($tuple:ident, $element:ident) => {
        impl $tuple for Arguments {
            type Ok = Value;
            type Error = serde_json::Error;

            fn $element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
                SerializeSeq::serialize_element(self, value)
            }

            fn end(self) -> Result<Value> {
                SerializeSeq::end(self)
            }
        }
    };
}

positional_tuple!(SerializeTuple, serialize_element);
positional_tuple!(SerializeTupleStruct, serialize_field);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_trailing_omitted_slots_disappear() {
        assert_eq!(
            positional((None::<u8>, 1, None::<u8>, None::<u8>)),
            Some(json!([null, 1]))
        );
        assert_eq!(positional(json!([1, null])), Some(json!([1, null])));
        assert_eq!(positional((1, vec![None::<u8>])), Some(json!([1, [null]])));
        assert_eq!(positional(()), Some(json!([])));
        assert_eq!(positional("not an array"), None);
    }
}
