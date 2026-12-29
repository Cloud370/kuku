use serde_yaml::Mapping;

pub fn split_yaml_frontmatter(content: &str) -> (Option<Mapping>, &str) {
    let Some((open, rest)) = content.trim_start().split_once('\n') else {
        return (None, content);
    };
    if open.trim_end() != "---" {
        return (None, content);
    }
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            if let Ok(mapping) = serde_yaml::from_str::<Mapping>(&rest[..offset]) {
                return (Some(mapping), &rest[offset + line.len()..]);
            }
            break;
        }
        offset += line.len();
    }
    (None, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_frontmatter() {
        let input = "---\nname: test\n---\nbody here";
        let (mapping, body) = split_yaml_frontmatter(input);
        assert!(mapping.is_some());
        assert_eq!(body.trim(), "body here");
    }

    #[test]
    fn no_frontmatter() {
        let input = "just plain text";
        let (mapping, body) = split_yaml_frontmatter(input);
        assert!(mapping.is_none());
        assert_eq!(body, "just plain text");
    }

    #[test]
    fn malformed_yaml_returns_none() {
        let input = "---\n{unmatched\n---\nbody";
        let (mapping, body) = split_yaml_frontmatter(input);
        assert!(mapping.is_none());
        assert_eq!(body, input);
        for markdown in [
            "---\nNever publish drafts.\n---\nReview.",
            "----\nname: role\n---\nReview.",
            "---\nname: role\n----\nReview.",
        ] {
            assert_eq!(split_yaml_frontmatter(markdown), (None, markdown));
        }
        let (_, body) = split_yaml_frontmatter("---\r\nname: role\r\n---\r\nReview.");
        assert_eq!(body, "Review.");
    }

    #[test]
    fn unclosed_frontmatter() {
        let input = "---\nname: test\nno closing delimiter";
        let (mapping, body) = split_yaml_frontmatter(input);
        assert!(mapping.is_none());
        assert_eq!(body, input);
    }

    #[test]
    fn leading_whitespace() {
        let input = "  \n---\nname: test\n---\nbody";
        let (mapping, _) = split_yaml_frontmatter(input);
        assert!(mapping.is_some());
    }
}
