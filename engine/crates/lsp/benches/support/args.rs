//! Cargo invokes harnessless benches for both testing and measurement.

pub fn dispatch(name: &str, args: impl Iterator<Item = String>, run: impl FnOnce()) {
    let mut list = false;
    let mut bench = false;
    let mut selected = true;
    for arg in args {
        match arg.as_str() {
            "--list" => list = true,
            "--bench" => bench = true,
            filter if !filter.starts_with('-') => selected &= name.contains(filter),
            _ => {}
        }
    }
    if list {
        println!("{name}: bench");
    } else if bench && selected {
        run();
    }
}
