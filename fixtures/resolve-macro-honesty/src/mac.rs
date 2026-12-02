macro_rules! ignore {
    ($($t:tt)*) => {};
}

pub(crate) fn mac() {
    ignore!(crate::a::y());
    let _ = stringify!(crate::a::x());
}
