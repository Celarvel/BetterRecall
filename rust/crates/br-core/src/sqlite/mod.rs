// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Safe wrapper over dynamically loaded `sqlite3mc.dll` (SQLite3MultipleCiphers).

pub mod ffi;

use std::ffi::{CStr, CString, c_int, c_void};
use std::marker::PhantomData;
use std::path::Path;
use std::ptr;

use thiserror::Error;

use ffi::{
    SQLITE_BLOB, SQLITE_BUSY, SQLITE_CANTOPEN, SQLITE_CORRUPT, SQLITE_DONE, SQLITE_FULL, SQLITE_INTERRUPT,
    SQLITE_IOERR, SQLITE_LOCKED, SQLITE_NOMEM, SQLITE_NOTADB, SQLITE_NULL, SQLITE_OK,
    SQLITE_OPEN_CREATE, SQLITE_OPEN_FULLMUTEX, SQLITE_OPEN_READWRITE, SQLITE_PROTOCOL,
    SQLITE_READONLY, SQLITE_ROW, Sqlite3, Sqlite3Stmt, SqliteApi,
    sqlite_transient,
};

#[derive(Debug, Error)]
pub enum SqliteError {
    #[error("SQLite3MC library load failed: {0}")]
    Load(String),
    #[error("SQLite error {code} (extended {extended_code}): {message}")]
    Sqlite {
        code: i32,
        extended_code: i32,
        message: String,
    },
    #[error("SQL or parameter contains an interior NUL byte")]
    NulByte,
    #[error("SQLite column {col} type mismatch: expected {expected}, got type {actual}")]
    TypeMismatch {
        col: i32,
        expected: &'static str,
        actual: i32,
    },
    #[error("SQLite parameter '{0}' not found")]
    MissingParameter(String),
    #[error("SQLite text column is not valid UTF-8")]
    InvalidUtf8,
}

impl SqliteError {
    pub fn code(&self) -> Option<i32> {
        match self {
            Self::Sqlite { code, .. } => Some(*code),
            _ => None,
        }
    }

    pub fn is_not_a_db(&self) -> bool {
        self.code() == Some(SQLITE_NOTADB)
    }

    pub fn is_corrupt(&self) -> bool {
        self.code().is_some_and(|c| c & 0xff == SQLITE_CORRUPT)
    }

    pub fn is_busy(&self) -> bool {
        self.code().is_some_and(|c| c & 0xff == SQLITE_BUSY)
    }

    pub fn is_temporary(&self) -> bool {
        self.code().is_some_and(|c| {
            matches!(
                c & 0xff,
                SQLITE_BUSY
                    | SQLITE_LOCKED
                    | SQLITE_NOMEM
                    | SQLITE_READONLY
                    | SQLITE_INTERRUPT
                    | SQLITE_IOERR
                    | SQLITE_FULL
                    | SQLITE_CANTOPEN
                    | SQLITE_PROTOCOL
            )
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Value<'a> {
    Null,
    Int(i32),
    Int64(i64),
    Real(f64),
    Text(&'a str),
    Blob(&'a [u8]),
}

impl From<i32> for Value<'_> {
    fn from(v: i32) -> Self {
        Self::Int(v)
    }
}

impl From<i64> for Value<'_> {
    fn from(v: i64) -> Self {
        Self::Int64(v)
    }
}

impl From<f64> for Value<'_> {
    fn from(v: f64) -> Self {
        Self::Real(v)
    }
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(v: &'a str) -> Self {
        Self::Text(v)
    }
}

impl<'a> From<&'a String> for Value<'a> {
    fn from(v: &'a String) -> Self {
        Self::Text(v.as_str())
    }
}

impl<'a> From<&'a [u8]> for Value<'a> {
    fn from(v: &'a [u8]) -> Self {
        Self::Blob(v)
    }
}

impl<'a, T> From<Option<T>> for Value<'a>
where
    T: Into<Value<'a>>,
{
    fn from(v: Option<T>) -> Self {
        match v {
            Some(inner) => inner.into(),
            None => Self::Null,
        }
    }
}

pub struct Connection {
    api: &'static SqliteApi,
    db: *mut Sqlite3,
}

// SAFETY: Connection owns the sqlite3 handle opened with SQLITE_OPEN_FULLMUTEX and has no thread-local state, so moving it across threads is sound.
unsafe impl Send for Connection {}

impl Connection {
    pub fn open(path: &Path) -> Result<Self, SqliteError> {
        let s = path.to_string_lossy();
        Self::open_str(&s, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX)
    }

    pub fn open_in_memory() -> Result<Self, SqliteError> {
        Self::open_str(":memory:", SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX)
    }

    fn open_str(path: &str, flags: c_int) -> Result<Self, SqliteError> {
        let api = ffi::api().map_err(SqliteError::Load)?;
        let c_path = CString::new(path).map_err(|_| SqliteError::NulByte)?;
        let mut db: *mut Sqlite3 = ptr::null_mut();
        // SAFETY: c_path is NUL-terminated UTF-8 and db is a valid stack out-pointer; handle is closed on error or Drop.
        let rc = unsafe { (api.open_v2)(c_path.as_ptr(), &mut db, flags, ptr::null()) };
        if rc != SQLITE_OK {
            let err = if !db.is_null() {
                let e = read_error(api, db, rc);
                // SAFETY: db is non-null from sqlite3_open_v2 and is closed once here before returning Err.
                unsafe {
                    (api.close_v2)(db);
                }
                e
            } else {
                SqliteError::Sqlite {
                    code: rc,
                    extended_code: rc,
                    message: format!("sqlite3_open_v2 failed ({rc})"),
                }
            };
            return Err(err);
        }
        Ok(Self { api, db })
    }

    pub fn exec_batch(&self, sql: &str) -> Result<(), SqliteError> {
        let c_sql = CString::new(sql).map_err(|_| SqliteError::NulByte)?;
        self.exec_batch_cstr(c_sql.as_ptr())
    }

    pub fn exec_batch_sensitive(&self, sql: &str) -> Result<(), SqliteError> {
        if sql.as_bytes().contains(&0) {
            return Err(SqliteError::NulByte);
        }
        // PRIVACY: sensitive SQL (such as PRAGMA key) is copied into a Zeroizing buffer so key bytes are wiped on drop.
        let mut buf = zeroize::Zeroizing::new(Vec::with_capacity(sql.len() + 1));
        buf.extend_from_slice(sql.as_bytes());
        buf.push(0);
        self.exec_batch_cstr(buf.as_ptr().cast::<std::ffi::c_char>())
    }

    fn exec_batch_cstr(&self, c_sql: *const std::ffi::c_char) -> Result<(), SqliteError> {
        let mut errmsg: *mut std::ffi::c_char = ptr::null_mut();
        // SAFETY: self.db is an open sqlite3 handle, c_sql is NUL-terminated UTF-8 from the caller, and errmsg is freed below if set.
        let rc = unsafe { (self.api.exec)(self.db, c_sql, None, ptr::null_mut(), &mut errmsg) };
        if rc != SQLITE_OK {
            let msg = if !errmsg.is_null() {
                // SAFETY: sqlite3_exec allocated a NUL-terminated error message string in errmsg.
                let s = unsafe { CStr::from_ptr(errmsg) }.to_string_lossy().into_owned();
                // SAFETY: errmsg was allocated by SQLite and is freed exactly once here.
                unsafe { (self.api.free)(errmsg.cast::<c_void>()) };
                s
            } else {
                read_errmsg(self.api, self.db)
            };
            // SAFETY: self.db is a live sqlite3 connection handle.
            let ext = unsafe { (self.api.extended_errcode)(self.db) };
            return Err(SqliteError::Sqlite {
                code: rc,
                extended_code: ext,
                message: msg,
            });
        }
        if !errmsg.is_null() {
            // SAFETY: errmsg was allocated by SQLite and is freed exactly once here.
            unsafe { (self.api.free)(errmsg.cast::<c_void>()) };
        }
        Ok(())
    }

    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>, SqliteError> {
        let bytes = sql.as_bytes();
        let mut stmt: *mut Sqlite3Stmt = ptr::null_mut();
        // SAFETY: self.db is open, bytes points to sql.len() valid UTF-8 bytes, and stmt is finalized by Statement::drop.
        let rc = unsafe {
            (self.api.prepare_v2)(
                self.db,
                bytes.as_ptr().cast::<std::ffi::c_char>(),
                bytes.len() as c_int,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK {
            return Err(read_error(self.api, self.db, rc));
        }
        Ok(Statement {
            api: self.api,
            db: self.db,
            stmt,
            _conn: PhantomData,
        })
    }

    pub fn execute(&self, sql: &str, params: &[(&str, Value<'_>)]) -> Result<usize, SqliteError> {
        let mut stmt = self.prepare(sql)?;
        stmt.bind_all(params)?;
        stmt.execute()
    }

    pub fn query_scalar_i64(
        &self,
        sql: &str,
        params: &[(&str, Value<'_>)],
    ) -> Result<Option<i64>, SqliteError> {
        let mut stmt = self.prepare(sql)?;
        stmt.bind_all(params)?;
        if !stmt.step()? {
            return Ok(None);
        }
        if stmt.is_null(0) {
            return Ok(None);
        }
        Ok(Some(stmt.get_i64(0)?))
    }

    pub fn query_scalar_string(
        &self,
        sql: &str,
        params: &[(&str, Value<'_>)],
    ) -> Result<Option<String>, SqliteError> {
        let mut stmt = self.prepare(sql)?;
        stmt.bind_all(params)?;
        if !stmt.step()? {
            return Ok(None);
        }
        stmt.get_opt_string(0)
    }

    pub fn changes(&self) -> usize {
        // SAFETY: self.db is a live sqlite3 connection handle.
        unsafe { (self.api.changes)(self.db).max(0) as usize }
    }

    pub fn last_insert_rowid(&self) -> i64 {
        // SAFETY: self.db is a live sqlite3 connection handle.
        unsafe { (self.api.last_insert_rowid)(self.db) }
    }

    pub fn busy_timeout(&self, ms: i32) -> Result<(), SqliteError> {
        // SAFETY: self.db is a live sqlite3 connection handle.
        let rc = unsafe { (self.api.busy_timeout)(self.db, ms as c_int) };
        if rc != SQLITE_OK {
            return Err(read_error(self.api, self.db, rc));
        }
        Ok(())
    }

    pub fn set_defensive(&self) -> Result<(), SqliteError> {
        const SQLITE_DBCONFIG_DEFENSIVE: c_int = 1010;
        self.switch_on(SQLITE_DBCONFIG_DEFENSIVE)
    }

    pub fn set_no_checkpoint_on_close(&self) -> Result<(), SqliteError> {
        const SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE: c_int = 1006;
        self.switch_on(SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE)
    }

    fn switch_on(&self, option: c_int) -> Result<(), SqliteError> {
        // SAFETY: self.db is a live sqlite3 connection handle; the options passed here take an int and a pointer that may be null.
        let rc = unsafe { (self.api.db_config)(self.db, option, 1 as c_int, ptr::null_mut::<c_int>()) };
        if rc != SQLITE_OK {
            return Err(read_error(self.api, self.db, rc));
        }
        Ok(())
    }

    pub fn is_autocommit(&self) -> bool {
        // SAFETY: self.db is a live sqlite3 connection handle.
        unsafe { (self.api.get_autocommit)(self.db) != 0 }
    }

    pub fn begin_transaction(&self) -> Result<Transaction<'_>, SqliteError> {
        // LOCK: a reader of the same file can hold the write lock for a moment. SQLite waits for it only when a transaction starts as a write; one that reads first fails at its first write without waiting.
        self.exec_batch("BEGIN IMMEDIATE")?;
        Ok(Transaction {
            conn: self,
            committed: false,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.db.is_null() {
            // SAFETY: Connection exclusively owns self.db and closes it once on drop; all Statements borrowing it have already dropped.
            unsafe {
                let _ = (self.api.close_v2)(self.db);
            }
            self.db = ptr::null_mut();
        }
    }
}

pub struct Transaction<'conn> {
    conn: &'conn Connection,
    committed: bool,
}

impl<'conn> Transaction<'conn> {
    pub fn commit(mut self) -> Result<(), SqliteError> {
        self.conn.exec_batch("COMMIT")?;
        self.committed = true;
        Ok(())
    }

    pub fn rollback(mut self) -> Result<(), SqliteError> {
        self.committed = true;
        self.conn.exec_batch("ROLLBACK")
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.committed && !self.conn.is_autocommit() {
            let _ = self.conn.exec_batch("ROLLBACK");
        }
    }
}

pub struct Statement<'conn> {
    api: &'static SqliteApi,
    db: *mut Sqlite3,
    stmt: *mut Sqlite3Stmt,
    _conn: PhantomData<&'conn Connection>,
}

impl Statement<'_> {
    pub fn bind_named(&mut self, name: &str, val: Value<'_>) -> Result<(), SqliteError> {
        let c_name = CString::new(name).map_err(|_| SqliteError::NulByte)?;
        // SAFETY: self.stmt is a live prepared statement and c_name is NUL-terminated UTF-8.
        let idx = unsafe { (self.api.bind_parameter_index)(self.stmt, c_name.as_ptr()) };
        if idx == 0 {
            return Err(SqliteError::MissingParameter(name.to_string()));
        }
        self.bind_index(idx, val)
    }

    pub fn bind_index(&mut self, idx: i32, val: Value<'_>) -> Result<(), SqliteError> {
        let rc = match val {
            // SAFETY: self.stmt is a live prepared statement owned by self.
            Value::Null => unsafe { (self.api.bind_null)(self.stmt, idx as c_int) },
            // SAFETY: self.stmt is a live prepared statement owned by self.
            Value::Int(v) => unsafe { (self.api.bind_int)(self.stmt, idx as c_int, v as c_int) },
            // SAFETY: self.stmt is a live prepared statement owned by self.
            Value::Int64(v) => unsafe { (self.api.bind_int64)(self.stmt, idx as c_int, v) },
            // SAFETY: self.stmt is a live prepared statement owned by self.
            Value::Real(v) => unsafe { (self.api.bind_double)(self.stmt, idx as c_int, v) },
            // SAFETY: self.stmt is live, s points to s.len() valid UTF-8 bytes, and SQLITE_TRANSIENT copies the buffer immediately.
            Value::Text(s) => unsafe {
                (self.api.bind_text)(
                    self.stmt,
                    idx as c_int,
                    s.as_ptr().cast::<std::ffi::c_char>(),
                    s.len() as c_int,
                    sqlite_transient(),
                )
            },
            // SAFETY: self.stmt is live, ptr is non-null and valid for b.len() bytes, and SQLITE_TRANSIENT copies the buffer immediately.
            Value::Blob(b) => unsafe {
                let ptr = if b.is_empty() {
                    ptr::NonNull::<u8>::dangling().as_ptr().cast::<c_void>()
                } else {
                    b.as_ptr().cast::<c_void>()
                };
                (self.api.bind_blob)(
                    self.stmt,
                    idx as c_int,
                    ptr,
                    b.len() as c_int,
                    sqlite_transient(),
                )
            },
        };
        if rc != SQLITE_OK {
            return Err(read_error(self.api, self.db, rc));
        }
        Ok(())
    }

    pub fn bind_all(&mut self, params: &[(&str, Value<'_>)]) -> Result<(), SqliteError> {
        for &(name, val) in params {
            self.bind_named(name, val)?;
        }
        Ok(())
    }

    pub fn reset(&mut self) -> Result<(), SqliteError> {
        // SAFETY: self.stmt is a live prepared statement owned by self.
        let rc = unsafe { (self.api.reset)(self.stmt) };
        if rc != SQLITE_OK {
            return Err(read_error(self.api, self.db, rc));
        }
        Ok(())
    }

    pub fn clear_bindings(&mut self) -> Result<(), SqliteError> {
        // SAFETY: self.stmt is a live prepared statement owned by self.
        let rc = unsafe { (self.api.clear_bindings)(self.stmt) };
        if rc != SQLITE_OK {
            return Err(read_error(self.api, self.db, rc));
        }
        Ok(())
    }

    pub fn step(&mut self) -> Result<bool, SqliteError> {
        // SAFETY: self.stmt is a live prepared statement owned by self.
        let rc = unsafe { (self.api.step)(self.stmt) };
        match rc {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            _ => Err(read_error(self.api, self.db, rc)),
        }
    }

    pub fn execute(&mut self) -> Result<usize, SqliteError> {
        while self.step()? {}
        // SAFETY: self.db is borrowed alive for 'conn via Statement.
        Ok(unsafe { (self.api.changes)(self.db).max(0) as usize })
    }

    pub fn column_type(&self, col: i32) -> i32 {
        // SAFETY: self.stmt is a live prepared statement owned by self.
        unsafe { (self.api.column_type)(self.stmt, col as c_int) }
    }

    pub fn is_null(&self, col: i32) -> bool {
        self.column_type(col) == SQLITE_NULL
    }

    pub fn get_i32(&self, col: i32) -> Result<i32, SqliteError> {
        // SAFETY: self.stmt is a live prepared statement positioned on a row.
        Ok(unsafe { (self.api.column_int)(self.stmt, col as c_int) })
    }

    pub fn get_opt_i32(&self, col: i32) -> Result<Option<i32>, SqliteError> {
        if self.is_null(col) {
            Ok(None)
        } else {
            self.get_i32(col).map(Some)
        }
    }

    pub fn get_i64(&self, col: i32) -> Result<i64, SqliteError> {
        // SAFETY: self.stmt is a live prepared statement positioned on a row.
        Ok(unsafe { (self.api.column_int64)(self.stmt, col as c_int) })
    }

    pub fn get_f64(&self, col: i32) -> Result<f64, SqliteError> {
        // SAFETY: self.stmt is a live prepared statement positioned on a row.
        Ok(unsafe { (self.api.column_double)(self.stmt, col as c_int) })
    }

    pub fn get_opt_f64(&self, col: i32) -> Result<Option<f64>, SqliteError> {
        if self.is_null(col) {
            Ok(None)
        } else {
            self.get_f64(col).map(Some)
        }
    }

    pub fn get_string(&self, col: i32) -> Result<String, SqliteError> {
        // SAFETY: self.stmt is a live prepared statement positioned on a row.
        let len = unsafe { (self.api.column_bytes)(self.stmt, col as c_int) };
        if len <= 0 {
            return Ok(String::new());
        }
        // SAFETY: self.stmt is a live prepared statement positioned on a row.
        let ptr = unsafe { (self.api.column_text)(self.stmt, col as c_int) };
        if ptr.is_null() {
            return Ok(String::new());
        }
        // SAFETY: ptr is non-null and SQLite keeps the column buffer valid for len bytes until the statement is stepped or reset.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
        std::str::from_utf8(bytes)
            .map(ToOwned::to_owned)
            .map_err(|_| SqliteError::InvalidUtf8)
    }

    pub fn get_opt_string(&self, col: i32) -> Result<Option<String>, SqliteError> {
        if self.is_null(col) {
            Ok(None)
        } else {
            self.get_string(col).map(Some)
        }
    }

    pub fn get_blob(&self, col: i32) -> Result<Vec<u8>, SqliteError> {
        let ty = self.column_type(col);
        if ty != SQLITE_BLOB {
            return Err(SqliteError::TypeMismatch {
                col,
                expected: "BLOB",
                actual: ty,
            });
        }
        // SAFETY: self.stmt is a live prepared statement positioned on a row with BLOB column col.
        let len = unsafe { (self.api.column_bytes)(self.stmt, col as c_int) };
        if len <= 0 {
            return Ok(Vec::new());
        }
        // SAFETY: self.stmt is a live prepared statement positioned on a row with BLOB column col.
        let ptr = unsafe { (self.api.column_blob)(self.stmt, col as c_int) };
        if ptr.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: ptr is non-null and SQLite keeps the BLOB buffer valid for len bytes until the statement is stepped or reset.
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize) };
        Ok(bytes.to_vec())
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            // SAFETY: Statement exclusively owns self.stmt and finalizes it once on drop.
            unsafe {
                let _ = (self.api.finalize)(self.stmt);
            }
            self.stmt = ptr::null_mut();
        }
    }
}

fn read_errmsg(api: &SqliteApi, db: *mut Sqlite3) -> String {
    // SAFETY: db is a live sqlite3 connection handle owned by the caller.
    let ptr = unsafe { (api.errmsg)(db) };
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: sqlite3_errmsg returns a NUL-terminated UTF-8 C string valid until the next SQLite API call on db.
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

fn read_error(api: &SqliteApi, db: *mut Sqlite3, rc: c_int) -> SqliteError {
    let code = if rc == SQLITE_OK {
        // SAFETY: db is a live sqlite3 connection handle owned by the caller.
        unsafe { (api.errcode)(db) }
    } else {
        rc
    };
    // SAFETY: db is a live sqlite3 connection handle owned by the caller.
    let extended_code = unsafe { (api.extended_errcode)(db) };
    let message = read_errmsg(api, db);
    SqliteError::Sqlite {
        code,
        extended_code,
        message,
    }
}
