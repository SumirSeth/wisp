use sha2::{Digest, Sha256};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{PCWSTR, w},
};

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub(crate) fn is_https_url(url: &str) -> bool {
    https_parts(url).is_ok()
}

fn https_parts(url: &str) -> Result<(Vec<u16>, u16, Vec<u16>), String> {
    if !url.starts_with("https://") || url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Err("Only https downloads are allowed.".into());
    }
    let url: Vec<_> = url.encode_utf16().collect();
    let mut parts = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };
    unsafe { WinHttpCrackUrl(&url, ICU_REJECT_USERPWD.0, &mut parts) }.map_err(|error| error.to_string())?;
    if parts.nScheme != WINHTTP_INTERNET_SCHEME_HTTPS || parts.dwHostNameLength == 0 {
        return Err("Only https downloads are allowed.".into());
    }
    // WinHttpCrackUrl points these fields into the input buffer when no
    // output storage is supplied. Keep that buffer alive through each copy.
    let copy = |data: windows::core::PWSTR, len: u32| {
        if len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(data.0, len as usize) }.to_vec()
        }
    };
    let mut host = copy(parts.lpszHostName, parts.dwHostNameLength);
    host.push(0);
    let mut path = copy(parts.lpszUrlPath, parts.dwUrlPathLength);
    if path.is_empty() {
        path.push(u16::from(b'/'));
    }
    path.extend(copy(parts.lpszExtraInfo, parts.dwExtraInfoLength));
    if let Some(fragment) = path.iter().position(|&c| c == u16::from(b'#')) {
        path.truncate(fragment);
    }
    path.push(0);
    Ok((host, parts.nPort, path))
}

/// Requests an https URL and returns the body. WinHTTP follows redirects and
/// uses the system proxy settings.
pub(crate) fn get(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let (host, port, path) = https_parts(url)?;
    let fail = |step: &str| format!("{step} failed: {}", windows::core::Error::from_thread().message());

    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    unsafe {
        let agent = wide(format!("Wisp/{}", env!("CARGO_PKG_VERSION")));
        let session = Handle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(fail("Opening a connection"));
        }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000).map_err(|e| e.to_string())?;
        let connection = Handle(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), port, 0));
        if connection.0.is_null() {
            return Err(fail("Connecting"));
        }
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(fail("Creating the request"));
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json, application/octet-stream\r\n"
            .encode_utf16()
            .collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)
            .and_then(|()| WinHttpReceiveResponse(request.0, std::ptr::null_mut()))
            .map_err(|error| format!("The download failed: {}", error.message()))?;

        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|error| error.message())?;
        if status != 200 {
            return Err(format!("GitHub returned HTTP {status}."));
        }

        let mut body = Vec::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            let remaining = (max_bytes - body.len()).saturating_add(1);
            let to_read = buffer.len().min(remaining) as u32;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), to_read, &mut read)
                .map_err(|error| format!("The download failed: {}", error.message()))?;
            if read == 0 {
                break;
            }
            if read as usize > max_bytes - body.len() {
                return Err(format!("The download exceeds {max_bytes} bytes."));
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(body)
    }
}

fn wide(value: impl AsRef<str>) -> Vec<u16> {
    value.as_ref().encode_utf16().chain(Some(0)).collect()
}
