use crate::array::{lin_array_length, LinArray};
use crate::string::{lin_string_from_bytes, LinString};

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
    let len = u32::try_from(out.len())
        .unwrap_or_else(|_| crate::fault::runtime_fault("CSV output exceeds 4 GB"));
    lin_string_from_bytes(out.as_ptr(), len)
}
