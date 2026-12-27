// Tests run through the real source module, but only pure fixtures.
#[path = "../src/brightness.rs"]
mod brightness;

// Deliberately opt-in: this only enumerates and reads brightness. It never calls adjust.
#[test]
#[ignore = "live read-only monitor probe; no Set calls"]
fn live_read_only_monitor_snapshot() {
    let displays = brightness::discover_displays().expect("display topology");
    assert!(!displays.is_empty());
    assert_eq!(displays.iter().map(|d| &d.id).collect::<std::collections::HashSet<_>>().len(), displays.len());
    let start = std::time::Instant::now();
    let samples = brightness::BrightnessBackend::new().snapshot().expect("snapshot");
    assert_eq!(samples.len(), displays.len());
    for display in &displays {
        let sample = samples.iter().find(|s| s["id"] == display.id).expect("exact stable target");
        if let Some(level) = sample["level"].as_f64() { assert!((0.0..=100.0).contains(&level)); }
        assert_eq!(sample["writeVerified"], false);
        println!("{} at ({}, {}) {}x{} dpi={} read={:?} enabled={} error={}", display.name, display.x, display.y, display.width, display.height, display.dpi, sample["level"].as_f64(), sample["enabled"], sample["error"]);
    }
    println!("Read-only snapshot completed in {} ms", start.elapsed().as_millis());
}
