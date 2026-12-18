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

#[cfg(test)]
mod tests {
    use super::*;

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
