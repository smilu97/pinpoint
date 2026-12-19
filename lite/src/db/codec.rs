use super::*;
use crate::native::v1::PSpan;
use prost::Message;
use rusqlite::{functions::FunctionFlags, types::ValueRef, Error::UserFunctionError};

const MAX: usize = 4 * 1024 * 1024;

pub(super) fn compress(span: &PSpan) -> Result<Vec<u8>> {
    let bytes = span.encode_to_vec();
    ensure!(bytes.len() <= MAX, "span exceeds collector limit");
    Ok(zstd::bulk::compress(&bytes, 1)?)
}

pub(super) fn configure(conn: &Connection, micro: bool) -> Result<()> {
    if micro {
        conn.execute_batch("PRAGMA cache_size=-1024; PRAGMA wal_autocheckpoint=512;")?;
    }
    conn.set_prepared_statement_cache_capacity(32);
    conn.create_scalar_function(
        "lite_span",
        2,
        FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_UTF8,
        |ctx| {
            let ValueRef::Blob(bytes) = ctx.get_raw(0) else {
                return ctx.get::<String>(0);
            };
            let data =
                zstd::bulk::decompress(bytes, MAX).map_err(|e| UserFunctionError(Box::new(e)))?;
            let span =
                PSpan::decode(data.as_slice()).map_err(|e| UserFunctionError(Box::new(e)))?;
            let mut payload = serde_json::json!(span);
            payload["collector_accept_time"] = ctx.get::<i64>(1)?.into();
            Ok(payload.to_string())
        },
    )?;
    Ok(())
}
