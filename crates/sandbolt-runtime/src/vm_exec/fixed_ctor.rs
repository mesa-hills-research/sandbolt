//! Fixed-layout construction.

#[cfg(test)]
thread_local! {
    /// Adds made by the add cache across a second prototype, and fills that
    /// shadow an inherited property.
    pub(crate) static CONTROL_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn bump(counter: &'static std::thread::LocalKey<std::cell::Cell<usize>>) {
    counter.with(|c| c.set(c.get() + 1));
}
