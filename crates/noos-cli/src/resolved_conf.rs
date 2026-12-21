#[must_use]
pub fn drop_in_after(names: &[String]) -> String {
    let _ = names;
    todo!(
        "99-noos-test-global.conf if it sorts, by bytes, after every name given; otherwise the \
         largest name given followed by -noos-test-global.conf"
    )
}

#[must_use]
pub fn global_dns_missing(server: &str, shown: &str, files: &[String]) -> Option<String> {
    let _ = (server, shown, files);
    todo!(
        "None if the Global: line of the `resolvectl dns` output shown lists server as one of its \
         words; otherwise the message naming server and the files, sorted by bytes"
    )
}
