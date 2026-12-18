//! 界面外框的展示规则：路径缩写。
/// 家目录及其子目录显示为 `~`，与 shell 提示符习惯一致。
pub fn display_path(path: &str, home: Option<&str>) -> String {
    let Some(home) = home
        .map(|home| home.trim_end_matches('/'))
        .filter(|home| !home.is_empty())
    else {
        return path.to_owned();
    };
    if path == home {
        "~".to_owned()
    } else if let Some(rest) = path.strip_prefix(home).filter(|rest| rest.starts_with('/')) {
        format!("~{rest}")
    } else {
        path.to_owned()
    }
}

/// 把显示用的路径拆成（前面的目录，最后一段），标题栏里前者淡、后者亮。
pub fn split_path(path: &str) -> (&str, &str) {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(index) if index + 1 < trimmed.len() => trimmed.split_at(index + 1),
        _ => ("", path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_splits_before_last_segment() {
        assert_eq!(split_path("~/work/app"), ("~/work/", "app"));
        assert_eq!(split_path("~"), ("", "~"));
        assert_eq!(split_path("/"), ("", "/"));
        assert_eq!(split_path("/tmp"), ("/", "tmp"));
        assert_eq!(split_path("~/a/"), ("~/", "a"));
    }

    #[test]
    fn home_is_abbreviated_only_on_path_boundaries() {
        let home = Some("/Users/me");
        assert_eq!(display_path("/Users/me", home), "~");
        assert_eq!(display_path("/Users/me/work/a b", home), "~/work/a b");
        assert_eq!(display_path("/Users/meow", home), "/Users/meow");
        assert_eq!(display_path("/tmp", home), "/tmp");
        assert_eq!(display_path("/Users/me/x", Some("/Users/me/")), "~/x");
        assert_eq!(display_path("/x", Some("")), "/x");
        assert_eq!(display_path("/x", None), "/x");
    }
}
