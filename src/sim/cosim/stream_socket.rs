// SPDX-FileCopyrightText: Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

//! A listening UNIX socket with one client at a time, for cosim's live outputs.

use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

/// Nothing here blocks: the listener and the client are both non-blocking. The
/// socket file goes away on drop.
pub(super) struct ClientSocket {
    path: PathBuf,
    listener: UnixListener,
    /// The connected client. Set to `None` to hang up.
    pub(super) client: Option<UnixStream>,
}

impl ClientSocket {
    /// Listen at `path`, replacing the socket of an earlier run but no other
    /// kind of file, nor a socket that something still listens on.
    pub(super) fn bind(path: PathBuf) -> Result<Self> {
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if !meta.file_type().is_socket() {
                return Err(Error::new(
                    ErrorKind::AlreadyExists,
                    format!("path {} exists and is not a socket", path.display()),
                ));
            }
            if UnixStream::connect(&path).is_ok() {
                return Err(Error::new(
                    ErrorKind::AddrInUse,
                    format!("something is already listening on {}", path.display()),
                ));
            }
            let _ = std::fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            path,
            listener,
            client: None,
        })
    }

    /// Take a waiting client if there isn't one.
    pub(super) fn accept(&mut self) {
        if self.client.is_some() {
            return;
        }
        if let Ok((stream, _)) = self.listener.accept() {
            if stream.set_nonblocking(true).is_ok() {
                clilog::info!("{}: client connected", self.path.display());
                self.client = Some(stream);
            }
        }
    }
}

impl Drop for ClientSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
