const DEFAULT: &str = "99-noos-test-global.conf";
const SUFFIX: &str = "-noos-test-global.conf";

#[must_use]
pub(crate) fn drop_in_after(names: &[String]) -> String {
    if names
        .iter()
        .all(|name| name.as_bytes() < DEFAULT.as_bytes())
    {
        return DEFAULT.to_owned();
    }
    let last = names
        .iter()
        .max_by(|left, right| left.as_bytes().cmp(right.as_bytes()))
        .expect("a name after the default");
    format!("{last}{SUFFIX}")
}

#[must_use]
pub(crate) fn global_dns_missing(server: &str, shown: &str, files: &[String]) -> Option<String> {
    let listed = shown
        .lines()
        .find_map(|line| line.strip_prefix("Global:"))
        .is_some_and(|global| global.split_whitespace().any(|word| word == server));
    if listed {
        return None;
    }
    let mut files = files.to_vec();
    files.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
    Some(format!(
        "`resolvectl dns` shows no {server} among the global DNS servers; \
         /etc/systemd/resolved.conf.d holds {}",
        files.join(", ")
    ))
}
