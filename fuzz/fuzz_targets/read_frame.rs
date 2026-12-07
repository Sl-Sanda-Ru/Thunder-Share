#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    rt.block_on(async {
        let mut buf = Vec::new();
        let mut r = data;
        while tshare_core::proto::read_frame(&mut r, &mut buf, true).await.is_ok() {}
    });
});
