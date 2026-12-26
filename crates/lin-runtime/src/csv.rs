use crate::array::{lin_array_length, LinArray};
use crate::map::{lin_map_length, map_value, order_key, LinMap};
use crate::string::{string_of, LinString};
use crate::tagged::TAG_STR;
use std::collections::HashSet;

unsafe fn elem_ptr<T>(arr: *const LinArray, i: usize) -> *const T {
    (*(*arr).data.add(i)).payload as *const T
}

fn write_field(out: &mut Vec<u8>, field: &[u8], delim: i32) {
    let special = |&b: &u8| i32::from(b) == delim || b == b'"' || b == b'\r' || b == b'\n';
    if !field.iter().any(special) {
        out.extend_from_slice(field);
        return;
    }
    out.push(b'"');
    for run in field.split_inclusive(|&b| b == b'"') {
        out.extend_from_slice(run);
        if run.ends_with(b"\"") {
            out.push(b'"');
        }
    }
    out.push(b'"');
}

/// `std/csv` `stringify`: every row on its own `\n`-terminated line, fields joined by `separator`
/// and quoted when they hold the `delim` byte, a quote, a CR or an LF. No rows give "".
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_csv_write(
    rows: *const LinArray,
    delim: i32,
    separator: *const LinString,
) -> *mut LinString {
    let sep = (*separator).as_str().as_bytes();
    let mut out = Vec::new();
    for r in 0..lin_array_length(rows) as usize {
        let row = elem_ptr::<LinArray>(rows, r);
        for c in 0..lin_array_length(row) as usize {
            if c > 0 {
                out.extend_from_slice(sep);
            }
            let field = elem_ptr::<LinString>(row, c);
            let bytes: &[u8] = if field.is_null() { b"" } else { (*field).as_str().as_bytes() };
            write_field(&mut out, bytes, delim);
        }
        out.push(b'\n');
    }
    string_of(&out)
}

/// `std/csv` `stringifyRecords`: a header line, then one line per record holding its values under the
/// header's keys ("" where it has none). The header is `columns`, or, when that is empty, every key
/// of the records in first-seen order.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_csv_write_records(
    records: *const LinArray,
    columns: *const LinArray,
    delim: i32,
    separator: *const LinString,
) -> *mut LinString {
    let sep = (*separator).as_str().as_bytes();
    let count = lin_array_length(records) as usize;
    let mut header: Vec<*const LinString> = (0..lin_array_length(columns) as usize)
        .map(|c| elem_ptr::<LinString>(columns, c))
        .collect();
    if header.is_empty() {
        let mut seen: HashSet<&str> = HashSet::new();
        for r in 0..count {
            let record = elem_ptr::<LinMap>(records, r);
            for i in 0..lin_map_length(record) as usize {
                let key = order_key(record, i) as *const LinString;
                // Records of one shape hold the same strings in the same places.
                if header.get(i) == Some(&key) {
                    continue;
                }
                if seen.insert((*key).as_str()) {
                    header.push(key);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (c, &name) in header.iter().enumerate() {
        if c > 0 {
            out.extend_from_slice(sep);
        }
        write_field(&mut out, (*name).as_str().as_bytes(), delim);
    }
    out.push(b'\n');
    for r in 0..count {
        let record = elem_ptr::<LinMap>(records, r);
        for (c, &name) in header.iter().enumerate() {
            if c > 0 {
                out.extend_from_slice(sep);
            }
            if let Some(value) = map_value(record, name) {
                if value.tag == TAG_STR {
                    write_field(&mut out, (*(value.payload as *const LinString)).as_str().as_bytes(), delim);
                }
            }
        }
        out.push(b'\n');
    }
    string_of(&out)
}
