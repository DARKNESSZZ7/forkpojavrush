//! Schema 27: twelve account colors. A ring (tone 5 … 8) or a tone out of range takes the first
//! free color of the default order; tones 1 … 4 and every other column stay as they were, and a
//! cut step leaves schema 26.
use rusqlite::Connection;

/// A schema 26 store with accounts of these tones, ids 1, 2, … in order.
fn schema_26(tones: &[i64]) -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    crate::schema::migrate_to(&mut conn, 26).unwrap();
    for (i, tone) in tones.iter().enumerate() {
        conn.execute(
            "INSERT INTO accounts(id, address, name, tone, settings) VALUES (?, ?, 'A', ?, '{\"sync_days\":30}')",
            (i as i64 + 1, format!("a{i}@example.com"), tone),
        )
        .unwrap();
    }
    conn
}

fn tones(conn: &Connection) -> Vec<i64> {
    conn.prepare("SELECT tone FROM accounts ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn rings_take_free_colors_and_dots_stay() {
    // Blue, a blue ring, Orange, an orange ring, Yellow: the rings take Magenta (4) and Green
    // (7), the first free colors of the order.
    let mut conn = schema_26(&[1, 5, 2, 6, 3]);
    crate::schema::migrate_to(&mut conn, 27).unwrap();
    assert_eq!(tones(&conn), vec![1, 4, 2, 7, 3]);
    let settings: String = conn
        .query_row("SELECT settings FROM accounts WHERE id = 2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(settings, "{\"sync_days\":30}");
}

#[test]
fn a_tone_out_of_range_takes_a_free_color() {
    let mut conn = schema_26(&[0, 1, 13, 4]);
    crate::schema::migrate_to(&mut conn, 27).unwrap();
    assert_eq!(tones(&conn), vec![2, 1, 7, 4]);
}

#[test]
fn past_twelve_accounts_the_least_used_color() {
    let mut list: Vec<i64> = vec![1, 2, 3, 4];
    list.extend(std::iter::repeat_n(5, 10));
    let mut conn = schema_26(&list);
    crate::schema::migrate_to(&mut conn, 27).unwrap();
    let after = tones(&conn);
    assert_eq!(&after[..4], &[1, 2, 3, 4]);
    // The eight new colors in the default order, then Blue and Orange again.
    assert_eq!(&after[4..], &[7, 11, 9, 10, 8, 5, 6, 12, 1, 2]);
}

#[test]
fn a_cut_step_keeps_schema_26_and_every_tone() {
    let mut conn = schema_26(&[5, 6]);
    conn.execute_batch(
        "CREATE TRIGGER stop BEFORE UPDATE OF tone ON accounts WHEN NEW.tone = 2
         BEGIN SELECT RAISE(ABORT, 'cut'); END;",
    )
    .unwrap();
    assert!(crate::schema::migrate_to(&mut conn, 27).is_err());
    assert_eq!(crate::schema::version(&conn).unwrap(), 26);
    assert_eq!(tones(&conn), vec![5, 6]);
}
