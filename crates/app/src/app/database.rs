use super::*;
use serde_json::json;
use std::io::Write;
#[derive(Default, serde::Deserialize)]
struct ResultSet {
    tables: Vec<String>,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    more: bool,
}
#[derive(Default)]
pub(super) struct Database {
    file: String,
    sql: String,
    page: usize,
    request: u64,
    result: ResultSet,
    loading: bool,
    error: String,
}
fn select(table: &str) -> String {
    format!("SELECT * FROM \"{}\"", table.replace('"', "\"\""))
}
fn query(root: &Path, file: &str, sql: &str, page: usize) -> Result<ResultSet, String> {
    let mut child = debugger::python(root, include_str!("sqlite_view.py"))?
        .spawn()
        .map_err(|e| format!("Нужен Python 3 с SQLite · {e}"))?;
    let payload = json!({"file":file,"sql":sql,"page":page});
    let Some(mut stdin) = child.stdin.take() else {
        return Err("Не удалось открыть stdin интерпретатора".into());
    };
    let write_result = stdin.write_all(payload.to_string().as_bytes());
    // Close stdin so the Python helper sees EOF and can finish.
    drop(stdin);
    if let Err(err) = write_result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err.to_string());
    }
    let result = child.wait_with_output().map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr)
            .chars()
            .take(350)
            .collect());
    }
    let data: serde_json::Value =
        serde_json::from_slice(&result.stdout).map_err(|e| e.to_string())?;
    if let Some(error) = data["error"].as_str() {
        return Err(error.into());
    }
    serde_json::from_value(data).map_err(|e| e.to_string())
}
impl IdeApp {
    pub(super) fn open_db(&mut self, file: String, c: &mut Context<Self>) {
        self.database = Database {
            file,
            request: self.database.request,
            ..Default::default()
        };
        self.db_query(String::new(), 0, c)
    }
    pub(super) fn db_query(&mut self, sql: String, page: usize, c: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let db = &mut self.database;
        db.request += 1;
        let token = (self.project_generation, db.request);
        let file = db.file.clone();
        db.loading = true;
        db.error.clear();
        self.sidebar_view = SidebarView::Database;
        self.sidebar_visible = true;
        self.changes.preview = None;
        c.notify();
        c.spawn(async move |view, c| {
            let (sql, result) = smol::unblock(move || {
                let r = query(&root, &file, &sql, page);
                (sql, r)
            })
            .await;
            let _ = view.update(c, |a, c| {
                let db = &mut a.database;
                if token != (a.project_generation, db.request) {
                    return;
                }
                db.loading = false;
                match result {
                    Ok(r) => {
                        db.sql = if sql.is_empty() {
                            r.tables.first().map(|t| select(t)).unwrap_or_default()
                        } else {
                            sql
                        };
                        db.page = page;
                        db.result = r
                    }
                    Err(e) => db.error = e,
                }
                c.notify()
            });
        })
        .detach()
    }
    pub(super) fn db_tables(&self, c: &mut Context<Self>) -> AnyElement {
        let d = &self.database;
        let mut panel = v_flex()
            .id("db-tables")
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .text_sm()
            .gap_1()
            .child(
                Button::new("pick-db")
                    .small()
                    .label("Открыть SQLite…")
                    .on_click(
                        c.listener(|a, _, w, c| a.ask_text(commands::Prompt::Database, w, c)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(c.theme().muted_foreground)
                    .child(d.file.clone()),
            );
        for (i, t) in d.result.tables.iter().enumerate() {
            let sql = select(t);
            panel = panel.child(
                div()
                    .id(("table", i))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .when(d.sql == sql, |el| el.bg(c.theme().accent))
                    .hover(|el| el.bg(c.theme().secondary_hover))
                    .child(t.clone())
                    .on_click(c.listener(move |a, _, _, c| a.db_query(sql.clone(), 0, c))),
            );
        }
        panel.into_any_element()
    }
    pub(super) fn db_grid(&self, c: &mut Context<Self>) -> AnyElement {
        let d = &self.database;
        let mut bar = h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .child(
                Button::new("db-sql")
                    .small()
                    .label("SQL…")
                    .on_click(c.listener(|a, _, w, c| {
                        a.ask_text(commands::Prompt::Sql(a.database.sql.clone()), w, c)
                    })),
            )
            .child(div().flex_1().truncate().text_sm().child(d.sql.clone()))
            .child(format!("Стр. {}", d.page + 1));
        for (id, label, enabled, step) in [
            ("db-back", "‹", d.page > 0, -1),
            ("db-next", "›", d.result.more, 1),
        ] {
            bar = bar.child(
                Button::new(id)
                    .small()
                    .disabled(d.loading || !enabled)
                    .label(label)
                    .on_click(c.listener(move |a, _, _, c| {
                        a.db_query(
                            a.database.sql.clone(),
                            a.database.page.saturating_add_signed(step),
                            c,
                        )
                    })),
            )
        }
        bar =
            bar.child(Button::new("db-close").small().ghost().label("×").on_click(
                c.listener(|a, _, w, c| a.toggle_sidebar_view(SidebarView::Files, w, c)),
            ));
        let mut rows = v_flex()
            .id("db-grid")
            .flex_1()
            .min_h(px(0.))
            .overflow_scroll()
            .text_sm()
            .font_family(c.theme().mono_font_family.clone());
        if d.loading {
            rows = rows.child("Загрузка…")
        } else if !d.error.is_empty() {
            rows = rows.child(div().p_3().text_color(c.theme().red).child(d.error.clone()))
        } else if d.result.columns.is_empty() {
            rows = rows.child("Нет таблиц")
        } else {
            for (i, row) in std::iter::once(&d.result.columns)
                .chain(d.result.rows.iter())
                .enumerate()
            {
                let mut line = h_flex()
                    .flex_shrink_0()
                    .w(px(180. * row.len() as f32))
                    .when(i % 2 == 0, |l| l.bg(c.theme().sidebar));
                for (j, text) in row.iter().enumerate() {
                    let value = text.clone();
                    line = line.child(
                        div()
                            .id(("db-cell", i * 100 + j))
                            .w(px(180.))
                            .flex_shrink_0()
                            .px_2()
                            .py_1()
                            .truncate()
                            .cursor_pointer()
                            .border_r_1()
                            .border_color(c.theme().border)
                            .when(i == 0, |cell| cell.text_color(c.theme().blue))
                            .child(value.clone())
                            .on_click(move |_, _, c| {
                                c.write_to_clipboard(ClipboardItem::new_string(value.clone()))
                            }),
                    )
                }
                rows = rows.child(line)
            }
        }
        v_flex()
            .flex_1()
            .min_h(px(0.))
            .child(bar)
            .child(rows)
            .into_any_element()
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{query, select};
    #[test]
    fn sqlite_readonly_and_pagination() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        assert!(std::process::Command::new("python3").current_dir(r).args(["-I","-c","import sqlite3; c=sqlite3.connect('t.db'); c.execute('create table data(i)'); c.executemany('insert into data values(?)',[(i,) for i in range(52)]); c.commit()"]).status().unwrap().success());
        let first = query(r, "t.db", "", 0).unwrap();
        assert_eq!(first.rows.len(), 50);
        assert!(first.more);
        assert!(query(r, "t.db", "delete from data", 0).is_err());
        assert_eq!(query(r, "t.db", &select("data"), 1).unwrap().rows.len(), 2);
    }
}
