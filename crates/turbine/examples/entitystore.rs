//! Example: the embedded entity store (`turbine::entitystore`).
//!
//! Demonstrates:
//! - Opening a `PersistentEntityStore` (the directory is Xodus-compatible:
//!   a JVM service can open it with `PersistentEntityStores.newInstance`)
//! - Entities with typed properties, links and a blob in one transaction
//! - Queries: ranges, sorting, link queries, case-insensitive equality
//! - Reading a blob as `std::io::Read`, deleting an entity
//!
//! Run with `cargo run -p turbine --example entitystore --features entitystore`.

use log::info;
use std::io::Read;
use turbine::entitystore::{EntityStoreConfig, PersistentEntityStore, Sort};

fn main() -> turbine::entitystore::Result<()> {
    simple_logger::SimpleLogger::new().init().ok();
    info!("=== Turbine Example: entitystore ===");

    let dir = std::env::temp_dir().join("turbine-entitystore-example");
    let _ = std::fs::remove_dir_all(&dir);
    let store =
        PersistentEntityStore::open(&dir, "persistentEntityStore", EntityStoreConfig::default())?;

    // A flight plan large enough to be stored as a file in `blobs/`.
    let plan: Vec<u8> = (0..64 * 1024u32).map(|i| (i % 251) as u8).collect();

    let mission_id = store.write(|tx| {
        let mission = tx.new_entity("Mission")?;
        mission.set("name", "Patrol north field")?;
        mission.set("created_at", 1_760_000_000_000i64)?;
        mission.set("priority", 3i32)?;

        for (callsign, battery) in [("HAWK-1", 87.5f64), ("OWL-2", 42.0), ("KITE-3", 64.0)] {
            let drone = tx.new_entity("Drone")?;
            drone.set("callsign", callsign)?;
            drone.set("battery_pct", battery)?;
            if battery > 50.0 {
                mission.add_link("assigned", &drone)?;
            }
        }

        for (i, (lat, lon)) in [(52.23, 21.01), (52.24, 21.03), (52.22, 21.05)]
            .iter()
            .enumerate()
        {
            let wp = tx.new_entity("Waypoint")?;
            wp.set("seq", i as i32)?;
            wp.set("lat", *lat)?;
            wp.set("lon", *lon)?;
            mission.add_link("waypoints", &wp)?;
        }

        mission.set_blob("flight_plan", &plan)?;
        Ok(mission.id())
    })?;
    info!("created mission {mission_id}");

    store.read(|tx| {
        let mission = tx.get(mission_id)?;
        info!(
            "mission: {}",
            mission.get::<String>("name")?.unwrap_or_default()
        );

        for wp in mission.links("waypoints")?.sorted_by("seq", Sort::Asc)? {
            let wp = wp?;
            info!(
                "  wp {} lat {:?}",
                wp.get::<i32>("seq")?.unwrap_or(-1),
                wp.get::<f64>("lat")?
            );
        }

        let ready = tx
            .find_range("Drone", "battery_pct", 50.0f64..)?
            .sorted_by("battery_pct", Sort::Desc)?;
        for d in ready.clone() {
            let d = d?;
            info!(
                "  ready: {} ({:?} %)",
                d.get::<String>("callsign")?.unwrap_or_default(),
                d.get::<f64>("battery_pct")?
            );
        }
        let candidates = tx
            .find_range("Mission", "priority", 2i32..)?
            .intersect(&tx.find_links("Mission", "assigned", &ready)?)?;
        info!(
            "missions with priority >= 2 and a ready drone: {}",
            candidates.count()?
        );

        let hawk = tx.find("Drone", "callsign", "hawk-1")?; // case-insensitive, as in Java
        info!("drones named hawk-1: {}", hawk.count()?);

        let mut blob = mission.blob("flight_plan")?.expect("flight plan stored");
        let mut bytes = Vec::new();
        blob.read_to_end(&mut bytes)?;
        assert_eq!(bytes, plan);
        info!("flight plan: {} bytes", bytes.len());
        Ok(())
    })?;

    store.write(|tx| {
        tx.get(mission_id)?.delete()?;
        Ok(())
    })?;
    store.read(|tx| {
        info!("missions left: {}", tx.all("Mission")?.count()?);
        Ok(())
    })?;

    store.close()?;
    info!("store directory: {}", dir.display());
    Ok(())
}
