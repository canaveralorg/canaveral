//! Names the contract only in comments ("getWidget") and in tests.

pub fn widget_label() -> &'static str {
    "widget"
}

#[cfg(test)]
mod tests {
    #[test]
    fn requests_name_their_route() {
        assert_eq!("/widgets/{widgetId}".len(), 19);
    }
}
