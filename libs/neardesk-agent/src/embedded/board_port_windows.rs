//! The legacy serial crate has no Windows write deadline; device queries must be bounded.
use std::{io, mem, os::windows::io::AsRawHandle};
use windows_sys::Win32::Devices::Communication::{
    GetCommState, SetCommState, SetCommTimeouts, COMMTIMEOUTS, DCB, NOPARITY, ONESTOPBIT,
};

pub(super) fn open(name: &str, baud: usize) -> Result<serial::SystemPort, String> {
    let port = serial::open(name).map_err(|e| format!("serial open failed: {e}"))?;
    let handle = port.as_raw_handle();
    // Set the complete 8N1 configuration before issuing any query. DTR/RTS and flow
    // control stay disabled; opening a port never deliberately requests a reset.
    let mut dcb: DCB = unsafe { mem::zeroed() };
    dcb.DCBlength = mem::size_of::<DCB>() as u32;
    if unsafe { GetCommState(handle, &mut dcb) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    dcb.BaudRate = baud as u32;
    dcb.ByteSize = 8;
    dcb.Parity = NOPARITY;
    dcb.StopBits = ONESTOPBIT;
    dcb._bitfield = 1; // fBinary; DTR/RTS, software/hardware flow control and parity checking disabled.
    if unsafe { SetCommState(handle, &dcb) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let timeouts = COMMTIMEOUTS {
        ReadIntervalTimeout: u32::MAX,
        ReadTotalTimeoutMultiplier: 0,
        ReadTotalTimeoutConstant: 100,
        WriteTotalTimeoutMultiplier: 0,
        WriteTotalTimeoutConstant: 100,
    };
    if unsafe { SetCommTimeouts(handle, &timeouts) } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(port)
}
