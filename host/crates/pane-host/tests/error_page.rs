use pane_host::error_page::error_page;

#[test]
fn error_page_names_app_and_reloads_start_page() {
    let html = error_page("Field <Notes> & Co", "pane-app://abc/index.html");
    assert!(html.contains("Field &lt;Notes&gt; &amp; Co stopped working"));
    assert!(!html.contains("<Notes>"));
    assert!(html.contains("href=\"pane-app://abc/index.html\""));
    assert!(html.contains(">Reload</a>"));
    assert!(!html.contains("<script"));
}
