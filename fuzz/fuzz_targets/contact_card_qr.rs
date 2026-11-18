#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| mesh_fuzz::contact_card_qr(data));
