//! Unit tests of `contacts.rs`.

use super::*;

fn contact(n: u128) -> contact::Model {
    contact::Model {
        id: Uuid::from_u128(n),
        name: format!("c{n}"),
        created_at: chrono::Utc::now(),
    }
}

#[test]
fn a_contact_takes_its_counts_or_zero() {
    let counts = HashMap::from([(Uuid::from_u128(1), (2, 5))]);
    let counted = with_counts(contact(1), &counts);
    assert_eq!((counted.confirmed_faces, counted.total_faces), (2, 5));
    let none = with_counts(contact(2), &counts);
    assert_eq!((none.confirmed_faces, none.total_faces), (0, 0));
    assert_eq!(none.name, "c2");
}
