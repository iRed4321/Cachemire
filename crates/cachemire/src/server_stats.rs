//! Keeps the "memory used" figure next to the keyspace panel's key count
//! current for the connected server, on a timer since it changes while the
//! app just sits there.

use crate::app::App;
use crate::{ConnectionState, MainWindow};
use std::cell::Cell;
use std::time::Duration;

use slint::ComponentHandle;

use cachemire_core::server_info::{self, format_bytes};

const REFRESH_INTERVAL: Duration = Duration::from_secs(3);

thread_local! {
    /// a reading is under way: the next tick waits for it
    static READING: Cell<bool> = const { Cell::new(false) };
}

pub fn init() {
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, REFRESH_INTERVAL, || crate::app::with(|app, window| read(app, window)));
    std::mem::forget(timer);
}

/// Reads the memory of the connection shown, if its pool is open (polling one not
/// connected would connect to it); a transient failure leaves the last value shown.
fn read(app: &App, window: &MainWindow) {
    let id = window.connection_id().to_string();
    if !app.state.redis_connections.is_connected(&id) {
        window.global::<ConnectionState>().set_memory("".into());
        return;
    }
    if READING.replace(true) {
        return;
    }
    let (state, ticket, asked) = (app.state.clone(), app.connection.current(), id.clone());
    let reading = async move { ticket.run(server_info::used_memory(&state, &asked)).await };
    crate::app::spawn(&app.rt, reading, move |_, window, read| {
        READING.set(false);
        if let Ok(Some(Ok(bytes))) = read
            && window.connection_id() == id.as_str()
        {
            window.global::<ConnectionState>().set_memory(format_bytes(bytes).into());
        }
    });
}
