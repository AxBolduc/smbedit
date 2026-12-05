//! Schema-driven decoding of individual objects for display/inspection.

use super::schema::Namespace;
use crate::util::{fmt_g, hex_bytes};

#[derive(Debug, Clone, Copy)]
enum Scalar {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
}

impl Scalar {
    fn of(type_name: &str) -> Option<Scalar> {
        Some(match type_name {
            "PUInt8" | "PBool" => Scalar::U8,
            "PInt8" | "PChar" => Scalar::I8,
            "PUInt16" => Scalar::U16,
            "PInt16" => Scalar::I16,
            "PUInt32" => Scalar::U32,
            "PInt32" => Scalar::I32,
            "PUInt64" => Scalar::U64,
            "PInt64" => Scalar::I64,
            "float" | "PFloat" | "PFloat32" => Scalar::F32,
            "double" => Scalar::F64,
            _ => return None,
        })
    }

    fn width(self) -> usize {
        match self {
            Scalar::U8 | Scalar::I8 => 1,
            Scalar::U16 | Scalar::I16 => 2,
            Scalar::U32 | Scalar::I32 | Scalar::F32 => 4,
            Scalar::U64 | Scalar::I64 | Scalar::F64 => 8,
        }
    }

    fn read(self, b: &[u8]) -> Value {
        let a = |n: usize| -> [u8; 8] {
            let mut out = [0u8; 8];
            out[..n].copy_from_slice(&b[..n]);
            out
        };
        match self {
            Scalar::U8 => Value::Int(b[0] as i128),
            Scalar::I8 => Value::Int(b[0] as i8 as i128),
            Scalar::U16 => Value::Int(u16::from_le_bytes([b[0], b[1]]) as i128),
            Scalar::I16 => Value::Int(i16::from_le_bytes([b[0], b[1]]) as i128),
            Scalar::U32 => Value::Int(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i128),
            Scalar::I32 => Value::Int(i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i128),
            Scalar::U64 => Value::Int(u64::from_le_bytes(a(8)) as i128),
            Scalar::I64 => Value::Int(i64::from_le_bytes(a(8)) as i128),
            Scalar::F32 => Value::Float(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
            Scalar::F64 => Value::Float(f64::from_le_bytes(a(8))),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    None,
    Int(i128),
    Float(f64),
    List(Vec<Value>),
    Bytes(Vec<u8>),
    Text(String),
}

impl Value {
    fn repr(&self) -> String {
        match self {
            Value::None => String::new(),
            Value::Int(v) => v.to_string(),
            Value::Float(v) => {
                // Python's repr keeps a ".0" on integral floats inside lists.
                let s = format!("{v}");
                if v.is_finite() && !s.contains(['.', 'e', 'E']) { format!("{s}.0") } else { s }
            }
            Value::List(items) => format!("[{}]", items.iter().map(Value::repr).collect::<Vec<_>>().join(", ")),
            Value::Bytes(b) => hex_bytes(b),
            Value::Text(t) => t.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub type_name: String,
    pub offset: u32,
    pub size: u32,
    pub value: Value,
    pub children: Vec<Field>,
}

impl Field {
    pub fn display(&self) -> String {
        if !self.children.is_empty() {
            return String::new();
        }
        match &self.value {
            Value::Float(v) => fmt_g(*v),
            other => other.repr(),
        }
    }
}

/// Find which (possibly nested) member sits at `offset`.
///
/// Returns `(dotted.path, containing_class_name)`.
pub fn resolve_member_path(ns: &Namespace, class: usize, offset: usize, depth: usize) -> (String, String) {
    if depth > 8 {
        return ("?".into(), String::new());
    }
    for member in ns.all_members(class) {
        let (start, size) = (member.offset as usize, member.size as usize);
        if start <= offset && offset < start + size.max(1) {
            if let Some(sub) = ns.class_for_type(member.type_id) {
                if member.size > 1 && !ns.all_members(sub).is_empty() {
                    let (path, container) = resolve_member_path(ns, sub, offset - start, depth + 1);
                    if path != "?" {
                        return (format!("{}.{}", member.name, path), container);
                    }
                }
            }
            return (member.name.clone(), ns.classes[class].name.clone());
        }
    }
    ("?".into(), String::new())
}

/// Best-effort decode of an object's fields from its bytes.
pub fn decode_object(ns: &Namespace, class: usize, data: &[u8], base: usize, depth: usize) -> Vec<Field> {
    let mut fields = Vec::new();
    if depth > 6 {
        return fields;
    }
    let layout_kind = ns.classes[class].layout_kind();
    for member in ns.all_members(class) {
        let start = base + member.offset as usize;
        let size = member.size as usize;
        let mut f = Field {
            name: member.name.clone(),
            type_name: member.type_name.clone(),
            offset: member.offset,
            size: member.size,
            value: Value::None,
            children: Vec::new(),
        };
        let sub = ns.class_for_type(member.type_id);
        let scalar = Scalar::of(&member.type_name);
        let out_of_range = |n: usize| start + n > data.len();
        if let Some(sc) = scalar.filter(|sc| size == sc.width()) {
            f.value = if out_of_range(size) { Value::Text("<out of range>".into()) } else { sc.read(&data[start..]) };
        } else if let Some(sc) = scalar.filter(|sc| size != 0 && size % sc.width() == 0) {
            f.value = if out_of_range(size) {
                Value::Text("<out of range>".into())
            } else {
                Value::List(data[start..start + size].chunks_exact(sc.width()).map(|c| sc.read(c)).collect())
            };
        } else if size == 4 && member.type_name.starts_with('P') && sub.is_none() {
            f.value = if out_of_range(4) { Value::Text("<out of range>".into()) } else { Scalar::U32.read(&data[start..]) };
        } else if let Some(sub) = sub.filter(|&s| size > 1 && !ns.all_members(s).is_empty()) {
            f.children = decode_object(ns, sub, data, start, depth + 1);
        } else if size == 1 && layout_kind == 3 {
            f.value = Value::Text("(reference, resolved by fixups)".into());
        } else {
            let s = start.min(data.len());
            f.value = Value::Bytes(data[s..(start + size).min(data.len())].to_vec());
        }
        fields.push(f);
    }
    fields
}
