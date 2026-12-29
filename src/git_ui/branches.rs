use std::collections::HashSet;

pub(super) fn extra_remotes<'a>(
    locals: impl Iterator<Item = &'a str>,
    remotes: &[String],
) -> Vec<String> {
    let local_names: HashSet<&str> = locals.collect();
    remotes
        .iter()
        .filter(|remote| {
            let short = remote
                .split_once('/')
                .map_or(remote.as_str(), |(_, name)| name);
            !local_names.contains(short)
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::extra_remotes;

    #[test]
    fn matches_only_after_the_first_slash_and_preserves_order_and_duplicates() {
        let remotes = [
            "z/topic",
            "origin/team/main",
            "main",
            "a/Main",
            "z/topic",
            "origin/sub/main",
            "bare",
        ]
        .map(String::from);
        assert_eq!(
            extra_remotes(["team/main", "main", "main"].into_iter(), &remotes),
            ["z/topic", "a/Main", "z/topic", "origin/sub/main", "bare"]
        );
    }

    #[test]
    fn handles_empty_lists_and_all_matched() {
        let remotes = ["origin/main".to_owned()];
        assert_eq!(extra_remotes(std::iter::empty(), &remotes), remotes);
        assert!(extra_remotes(std::iter::once("main"), &[]).is_empty());
        assert!(extra_remotes(std::iter::once("main"), &remotes).is_empty());
    }
}
