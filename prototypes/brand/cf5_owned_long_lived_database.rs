#[path = "mini.rs"]
mod mini;
use mini::*;
struct Host<'b> { db: Db<'b> }
fn main() {
    // a host that owns its database, as an analysis host does, built outside any scope:
    let _host: Host<'static> = Host { db: Db::new_unscoped() };
}
