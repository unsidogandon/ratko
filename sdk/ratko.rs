//! Minimal Rust SDK for the Ratko v1 text-command ABI.
//! Include with `#[path = "../sdk/ratko.rs"] mod ratko;`.
use std::sync::Mutex;

static BUFFER: Mutex<[u8; 16384]> = Mutex::new([0; 16384]);

#[unsafe(no_mangle)]
pub extern "C" fn ratko_buffer() -> i32 {
    BUFFER.lock().unwrap().as_mut_ptr() as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn ratko_run(len: i32) -> i32 {
    let mut data = BUFFER.lock().unwrap();
    let reply = if len == 0 {
        crate::MANIFEST.to_owned()
    } else {
        let request = std::str::from_utf8(&data[..len as usize]).unwrap();
        let (header, args) = request.split_once('\n').unwrap();
        let mut parts = header.split('\0');
        let command = parts.next().unwrap();
        let config = parts.filter_map(|p| p.split_once('=')).collect();
        crate::run(command, args, &config)
    };
    if reply.len() > data.len() {
        return -1;
    }
    data[..reply.len()].copy_from_slice(reply.as_bytes());
    reply.len() as i32
}
