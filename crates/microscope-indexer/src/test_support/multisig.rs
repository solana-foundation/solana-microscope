use std::collections::BTreeSet;

pub fn normalized_action_names(source: &str) -> BTreeSet<&str> {
    let from_lists = source
        .match_indices("&[\"")
        .filter_map(|(start, matched)| {
            let list = &source[start + matched.len()..];
            Some(&list[..list.find(']')?])
        })
        .flat_map(|list| list.split(','))
        .map(|entry| entry.trim().trim_matches('"'));
    let from_match_arms = source
        .match_indices("=> \"")
        .filter_map(|(start, matched)| {
            let arm = &source[start + matched.len()..];
            Some(&arm[..arm.find('"')?])
        })
        .filter(|action| !action.is_empty());
    from_lists.chain(from_match_arms).collect()
}
