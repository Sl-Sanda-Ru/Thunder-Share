#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = tshare_core::proto::decode_msg(data);
    let _ = tshare_core::discovery::Beacon::decode(data);
});
