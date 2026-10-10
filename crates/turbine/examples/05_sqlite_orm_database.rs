//! Example 05: SQLite Database and ORM in Turbine.
//!
//! Demonstrates creating SQLite databases in TurbineContext, executing ORM queries,
//! managing transactions, and using connection pooling with Diesel ORM.

use diesel::prelude::*;
use log::info;
use turbine::prelude::*;

diesel::table! {
    waypoints (id) {
        id -> Integer,
        label -> Text,
        latitude -> Double,
        longitude -> Double,
        altitude -> Double,
    }
}

#[derive(Queryable, Selectable, Insertable, Debug, PartialEq)]
#[diesel(table_name = waypoints)]
pub struct Waypoint {
    pub id: i32,
    pub label: String,
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: f64,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = waypoints)]
pub struct NewWaypoint {
    pub label: String,
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: f64,
}

fn main() -> Result<(), TurbineError> {
    simple_logger::init_with_level(log::Level::Info).ok();
    info!("=== Turbine Example: 05_sqlite_orm_database ===");

    // 1. Create Turbine context
    let context = TurbineContext::builder("navigation_node")
        .namespace("robot")
        .build()?;

    // 2. Create in-memory or file-based SQLite database with custom configuration
    let db_config = DatabaseConfig::in_memory_shared("nav_db")
        .max_connections(5)
        .foreign_keys(true);

    let db = context.create_database_with_config("mission_store", db_config)?;
    info!("Initialized database: '{}'", db.name());

    // 3. Create schema
    db.batch_execute(
        "CREATE TABLE waypoints (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            label TEXT NOT NULL,
            latitude DOUBLE NOT NULL,
            longitude DOUBLE NOT NULL,
            altitude DOUBLE NOT NULL
        );",
    )?;
    info!("Created 'waypoints' table.");

    // 4. Insert data using Diesel ORM
    db.with_connection(|conn| {
        let items = vec![
            NewWaypoint {
                label: "Waypoint Alpha".to_string(),
                latitude: 52.2297,
                longitude: 21.0122,
                altitude: 110.0,
            },
            NewWaypoint {
                label: "Waypoint Beta".to_string(),
                latitude: 50.0647,
                longitude: 19.9450,
                altitude: 220.0,
            },
            NewWaypoint {
                label: "Waypoint Gamma".to_string(),
                latitude: 54.3520,
                longitude: 18.6466,
                altitude: 15.0,
            },
        ];

        diesel::insert_into(waypoints::table)
            .values(&items)
            .execute(conn)
    })?;
    info!("Inserted 3 waypoints into SQLite database.");

    // 5. Query data using type-safe Diesel query builder in a transaction
    let retrieved: Vec<Waypoint> = db.transaction(|conn| {
        waypoints::table
            .filter(waypoints::altitude.gt(50.0))
            .order(waypoints::altitude.desc())
            .load::<Waypoint>(conn)
    })?;

    info!("Queried waypoints with altitude > 50m:");
    for wp in &retrieved {
        info!(
            "  [{}] '{}' at lat={:.4}, lon={:.4}, alt={:.1}m",
            wp.id, wp.label, wp.latitude, wp.longitude, wp.altitude
        );
    }

    info!("=== Example completed successfully ===");
    Ok(())
}
