use unrealizer_core::assets::sound;
use unrealizer_core::ir::TrackerFormat;
use unrealizer_core::package::Package;

#[test]
fn extracts_wav_from_real_ue1_uax() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-assets/ue1/AmbOutside.uax");
    let bytes = std::fs::read(&path).unwrap();
    let pkg = Package::parse(&bytes).unwrap();
    let sound = sound::read_first_sound(&pkg, &bytes).expect("extract WAV");
    assert_eq!(&sound.wav[..4], b"RIFF");
    assert_eq!(&sound.wav[8..12], b"WAVE");
    assert!(sound.wav.len() > 44);
}

#[test]
fn detects_s3m_in_real_ue1_umx() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-assets/ue1/Chizra1.umx");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(TrackerFormat::detect(&bytes), TrackerFormat::S3m);
}
