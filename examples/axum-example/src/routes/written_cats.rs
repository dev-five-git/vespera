//! Handlers a macro of another file writes and names (see `written`).

pub struct Cat {
    pub id: u32,
}

crate::written::crud!(Cat);
