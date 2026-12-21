//! The checks of the Databases forms, before anything is sent: a new
//! database's name and engine, and the service a database is connected to.

use canaveral_sdk::types::{DatabaseEngine, Id};

use crate::model::{
    errors::{self, Wording},
    text::databases::ENGINES,
};

/// A service of the project, as a database's connection names it. The
/// Databases screen needs only its ID and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceName {
    pub id: Id,
    pub name: String,
}

impl ServiceName {
    pub fn disambiguate(services: &mut [Self]) {
        let mut counts = std::collections::HashMap::new();
        for service in services.iter() {
            *counts.entry(service.name.clone()).or_insert(0usize) += 1;
        }
        for service in services {
            if counts[&service.name] > 1 {
                service.name = format!("{} ({})", service.name, service.id);
            }
        }
    }
}

/// A new database, as its form describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseEntry {
    pub name: String,
    pub engine: DatabaseEngine,
}

/// The longest name the contract allows.
const NAME_MAX: usize = 63;

/// Whether `name` is a DNS label as the contract asks: 1 to 63 lowercase
/// letters, digits and hyphens, starting and ending with a letter or digit.
fn is_label(name: &str) -> bool {
    let edge = |character: char| character.is_ascii_lowercase() || character.is_ascii_digit();
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .chars()
            .all(|character| edge(character) || character == '-')
        && name.starts_with(edge)
        && name.ends_with(edge)
}

/// The form of a new database: a name that is a DNS label, and one of the
/// engines offered.
pub fn database(name: &str, engine: Option<usize>) -> Result<DatabaseEntry, Wording> {
    let name = name.trim();
    if !is_label(name) {
        return Err(errors::DATABASE_NAME_INVALID);
    }
    let engine = engine
        .and_then(|index| ENGINES.get(index))
        .cloned()
        .ok_or(errors::ENGINE_MISSING)?;
    Ok(DatabaseEntry {
        name: name.to_owned(),
        engine,
    })
}

/// The service chosen in the connect form, from the services it offered. A
/// choice of the service the database is already connected to changes
/// nothing, and is refused before sending.
pub fn binding(
    choice: Option<usize>,
    services: &[ServiceName],
    current: Option<Id>,
) -> Result<Id, Wording> {
    let id = choice
        .and_then(|index| services.get(index))
        .map(|service| service.id)
        .ok_or(errors::SERVICE_MISSING)?;
    if current == Some(id) {
        return Err(errors::ALREADY_CONNECTED);
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_name_is_a_dns_label() {
        assert_eq!(
            database(" orders-2 ", Some(0)),
            Ok(DatabaseEntry {
                name: "orders-2".into(),
                engine: DatabaseEngine::Postgresql,
            })
        );
        assert_eq!(
            database("cache", Some(1)).map(|entry| entry.engine),
            Ok(DatabaseEngine::Sqlite)
        );
        assert!(database(&"a".repeat(63), Some(0)).is_ok());
        for name in [
            "",
            "Orders",
            "-orders",
            "orders-",
            "or_ders",
            "orders db",
            "ördërs",
        ] {
            assert_eq!(
                database(name, Some(0)),
                Err(errors::DATABASE_NAME_INVALID),
                "{name}"
            );
        }
        assert_eq!(
            database(&"a".repeat(64), Some(0)),
            Err(errors::DATABASE_NAME_INVALID)
        );
        assert_eq!(database("orders", None), Err(errors::ENGINE_MISSING));
        assert_eq!(database("orders", Some(2)), Err(errors::ENGINE_MISSING));
    }

    #[test]
    fn a_connection_names_one_of_the_services_offered() {
        let api: Id = "2c000000-0000-4000-8000-000000000001".parse().unwrap();
        let worker: Id = "2c000000-0000-4000-8000-000000000002".parse().unwrap();
        let services = [
            ServiceName {
                id: api,
                name: "Example API".into(),
            },
            ServiceName {
                id: worker,
                name: "Example Worker".into(),
            },
        ];
        assert_eq!(binding(Some(1), &services, None), Ok(worker));
        assert_eq!(binding(Some(1), &services, Some(api)), Ok(worker));
        assert_eq!(
            binding(Some(0), &services, Some(api)),
            Err(errors::ALREADY_CONNECTED)
        );
        assert_eq!(binding(None, &services, None), Err(errors::SERVICE_MISSING));
        assert_eq!(binding(Some(0), &[], None), Err(errors::SERVICE_MISSING));
    }
}
