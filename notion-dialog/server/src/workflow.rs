//! A stored JavaScript function runs with data from exactly one Dialog database.
//! The only effect it can return is validated and committed by the normal row planner.
use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail, ensure};
use dialog_corpus::Value;
use rquickjs::{CatchResultExt, Context, Function, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::model::{App, Plan, to_json};
use crate::schema::{TRASHED, TYPE};
use crate::store::{Change, Store, entity};

const PREFIX: &str = "notion.operation/";
const SDK: &str = r#"(function(snapshot, readFacts, findEntities, querySources) {
    const functions = new Map();
    const db = {
        rows: snapshot.rows,
        properties: snapshot.properties,
        facts: id => JSON.parse(readFacts(id)),
        find: (attribute, value) => JSON.parse(findEntities(attribute, JSON.stringify(value))),
        query(name, args = {}) {
            if (!Object.hasOwn(querySources, name)) throw Error('Unknown query: ' + name);
            if (!functions.has(name)) functions.set(name, (0, eval)('(' + querySources[name] + '\n)'));
            return functions.get(name)(db, args);
        },
        update: (id, values) => ({update: id, values}),
        create: (title, values = {}) => ({create: title, values})
    };
    return db;
})"#;

#[derive(Serialize, Deserialize)]
struct Definition {
    name: String,
    kind: String,
    description: String,
    source: String,
}

fn text<'a>(args: &'a Json, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| anyhow!("expected string {key}"))
}

fn runtime() -> Result<(Runtime, Context)> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(32 << 20);
    rt.set_max_stack_size(512 << 10);
    let deadline = Instant::now() + Duration::from_millis(500);
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));
    let ctx = Context::full(&rt)?;
    Ok((rt, ctx))
}

fn compile<'js>(ctx: &rquickjs::Ctx<'js>, source: &str) -> Result<Function<'js>> {
    ctx.eval(format!("({source}\n)"))
        .catch(ctx)
        .map_err(|e| anyhow!("{e}"))
}

async fn definitions(app: &App, db: &str) -> Result<Vec<Definition>> {
    let attrs = app.attrs(db).await?;
    ensure!(
        matches!(attrs.get(TYPE), Some(Value::String(t)) if t == "database")
            && !matches!(attrs.get(TRASHED), Some(Value::Boolean(true))),
        "expected a live database"
    );
    attrs
        .iter()
        .filter(|(k, _)| k.starts_with(PREFIX))
        .map(|(_, v)| match v {
            Value::String(s) => Ok(serde_json::from_str(s)?),
            _ => bail!("invalid stored operation"),
        })
        .collect()
}

pub async fn list(app: &App, args: &Json) -> Result<Json> {
    Ok(json!({"operations": definitions(app, text(args,"database")?).await?}))
}

pub async fn define(app: &App, args: &Json) -> Result<Plan> {
    let db = text(args, "database")?;
    let def: Definition = serde_json::from_value(args.clone())?;
    ensure!(
        !def.name.is_empty()
            && def.name.len() <= 64
            && def
                .name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'),
        "use a lowercase operation name with letters, digits or underscores"
    );
    ensure!(
        matches!(def.kind.as_str(), "query" | "action"),
        "expected kind query or action"
    );
    ensure!(def.source.len() <= 65536, "operation exceeds 64 KiB");
    definitions(app, db).await?;
    let source = def.source.clone();
    tokio::task::spawn_blocking(move || {
        let (_rt, ctx) = runtime()?;
        ctx.with(|ctx| compile(&ctx, &source).map(drop))
    })
    .await??;
    Ok(Plan::new(
        vec![Change::Set(
            entity(db)?,
            format!("{PREFIX}{}", def.name),
            Value::String(serde_json::to_string(&def)?),
        )],
        json!({"name":def.name,"kind":def.kind}),
    ))
}

fn lookup_value(value: Json) -> Result<Value> {
    Ok(match value {
        Json::String(text) => Value::String(text),
        Json::Bool(flag) => Value::Boolean(flag),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::SignedInt(i.into()),
            None => Value::Float(n.as_f64().ok_or_else(|| anyhow!("invalid number"))?),
        },
        Json::Object(fields) if fields.len() == 1 => {
            let id = fields
                .get("entity")
                .and_then(Json::as_str)
                .ok_or_else(|| anyhow!("expected an entity reference"))?;
            Value::Entity(entity(id)?)
        }
        _ => bail!("expected text, boolean, number or an entity reference"),
    })
}

fn evaluate(
    source: &str,
    snapshot: Json,
    queries: Json,
    args: Json,
    ids: HashSet<String>,
    store: Store,
) -> Result<Json> {
    let handle = tokio::runtime::Handle::current();
    let (_rt, context) = runtime()?;
    context.with(|ctx| {
        let find_handle = handle.clone();
        let find_store = store.clone();
        let scope = ids.clone();
        let find = Function::new(
            ctx.clone(),
            move |ctx: rquickjs::Ctx<'_>, attribute: String, encoded: String| {
                let lookup = || -> Result<String> {
                    ensure!(
                        attribute.starts_with(crate::store::PREFIX),
                        "expected a workspace attribute"
                    );
                    let value = lookup_value(serde_json::from_str(&encoded)?)?;
                    let hits = find_handle.block_on(find_store.having(&attribute, value))?;
                    Ok(json!(
                        hits.into_iter()
                            .filter(|id| scope.contains(id))
                            .collect::<Vec<_>>()
                    )
                    .to_string())
                };
                lookup().map_err(|e| rquickjs::Exception::throw_message(&ctx, &e.to_string()))
            },
        )?;
        let facts = Function::new(
            ctx.clone(),
            move |ctx: rquickjs::Ctx<'_>, id: String| -> rquickjs::Result<String> {
                if !ids.contains(&id) {
                    return Err(rquickjs::Exception::throw_message(
                        &ctx,
                        "entity outside this database",
                    ));
                }
                let attrs = handle
                    .block_on(store.attrs(&id))
                    .map_err(|e| rquickjs::Exception::throw_message(&ctx, &e.to_string()))?;
                let facts: serde_json::Map<_, _> =
                    attrs.into_iter().map(|(k, v)| (k, to_json(&v))).collect();
                Ok(Json::Object(facts).to_string())
            },
        )?;
        let sdk: Function = ctx.eval(SDK)?;
        let db: rquickjs::Object = sdk.call((
            ctx.json_parse(snapshot.to_string())?,
            facts,
            find,
            ctx.json_parse(queries.to_string())?,
        ))?;
        let f = compile(&ctx, source)?;
        let result: rquickjs::Value = f
            .call((db, ctx.json_parse(args.to_string())?))
            .catch(&ctx)
            .map_err(|e| anyhow!("{e}"))?;
        ensure!(!result.is_promise(), "return a synchronous result");
        let encoded = ctx
            .json_stringify(result)
            .catch(&ctx)
            .map_err(|e| anyhow!("{e}"))?
            .ok_or_else(|| anyhow!("return a JSON value"))?
            .to_string()?;
        Ok(serde_json::from_str(&encoded)?)
    })
}

async fn invoke(app: &App, args: &Json, kind: &str) -> Result<(Json, HashSet<String>)> {
    let db = text(args, "database")?;
    let name = text(args, "name")?;
    let operations = definitions(app, db).await?;
    let queries: serde_json::Map<_, _> = operations
        .iter()
        .filter(|op| op.kind == "query")
        .map(|op| (op.name.clone(), json!(op.source)))
        .collect();
    let def = operations
        .into_iter()
        .find(|d| d.name == name && d.kind == kind)
        .ok_or_else(|| anyhow!("unknown {kind} {name} in database {db}"))?;
    let inputs = args.get("args").cloned().unwrap_or(json!({}));
    ensure!(inputs.is_object(), "args must be an object");
    let mut snapshot = app
        .query_database(db, &json!({"filters":[],"sorts":[]}))
        .await?;
    crate::model::name_values(&mut snapshot);
    let ids: HashSet<String> = snapshot["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let mut scope = ids.clone();
    scope.insert(db.into());
    let store = app.store.clone();
    let value = tokio::task::spawn_blocking(move || {
        evaluate(
            &def.source,
            snapshot,
            Json::Object(queries),
            inputs,
            scope,
            store,
        )
    })
    .await??;
    Ok((value, ids))
}

pub async fn query(app: &App, args: &Json) -> Result<Json> {
    Ok(json!({"value": invoke(app,args,"query").await?.0}))
}

pub async fn action(app: &App, args: &Json) -> Result<(Json, Plan)> {
    let db = text(args, "database")?;
    let (effect, ids) = invoke(app, args, "action").await?;
    ensure!(
        effect.as_object().is_some_and(|o| o.len() == 2) && effect["values"].is_object(),
        "return db.update(id, values) or db.create(title, values)"
    );
    let mut plan = if let Some(id) = effect["update"].as_str() {
        ensure!(ids.contains(id), "update target outside this database");
        app.plan_update_row(id, &effect["values"]).await?
    } else if effect["create"].is_string() {
        app.plan_create_row(
            db,
            &json!({"title":effect["create"],"values":effect["values"]}),
        )
        .await?
    } else {
        bail!("expected update or create");
    };
    plan.coalesce = None;
    Ok((effect, plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::run;

    #[tokio::test]
    async fn shared_workflow_handles_dependencies_preview_and_competing_actions() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("notion-workflow-{}", crate::model::new_id()));
        let app = App::new(Store::open(dir.to_str().unwrap()).await?);
        let db = run(&app, "create_database", json!({"properties":[{"name":"Status","type":"status"},{"name":"Owner","type":"text"}]})).await?["id"].clone();
        run(
            &app,
            "add_property",
            json!({"database":db,"name":"Blockers","type":"relation","relation":db}),
        )
        .await?;
        let blocker =
            run(&app, "create_row", json!({"database":db,"title":"A"})).await?["id"].clone();
        let issue = run(
            &app,
            "create_row",
            json!({"database":db,"title":"B","values":{"Blockers":[blocker]}}),
        )
        .await?["id"]
            .clone();
        for (name, kind, source) in [
            (
                "ready",
                "query",
                r#"(db) => db.rows.filter(row =>
                    row.values.Status !== 'Done' && !row.values.Owner &&
                    (row.values.Blockers || []).every(id =>
                        db.rows.some(other => other.id === id && other.values.Status === 'Done'))
                ).map(({id, title}) => ({id, title}))"#,
            ),
            (
                "claim",
                "action",
                r#"(db, {id, owner}) => {
                    if (!db.query('ready', {}).some(row => row.id === id))
                        throw Error('Row unavailable');
                    return db.update(id, {Owner: owner, Status: 'In progress'});
                }"#,
            ),
            (
                "inspect",
                "query",
                "(db, {id}) => db.find('notion.block/type', 'page').includes(id) ? db.facts(id)['notion.block/text'] : db.facts(id)",
            ),
        ] {
            run(
                &app,
                "define_operation",
                json!({"database":db,"name":name,"kind":kind,"description":name,"source":source}),
            )
            .await?;
        }
        drop(app);
        let app = App::new(Store::open(dir.to_str().unwrap()).await?);
        assert_eq!(
            list(&app, &json!({"database":db})).await?["operations"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let inspect = |id: Json| json!({"database":db,"name":"inspect","args":{"id":id}});
        assert_eq!(
            run(&app, "run_query", inspect(issue.clone())).await?["value"],
            "B"
        );
        assert!(
            run(&app, "run_query", inspect(json!("workspace")))
                .await
                .is_err()
        );
        let ready = json!({"database":db,"name":"ready"});
        let claim = json!({"database":db,"name":"claim","args":{"id":issue,"owner":"Alex"}});
        assert_eq!(
            run(&app, "run_query", ready.clone()).await?["value"],
            json!([{"id":blocker,"title":"A"}])
        );
        assert!(
            run(&app, "run_action", claim.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("Row unavailable")
        );
        run(
            &app,
            "update_row",
            json!({"id":blocker,"values":{"Status":"Done"}}),
        )
        .await?;
        let preview = run(&app, "preview_action", claim.clone()).await?;
        assert_eq!(
            preview["effect"],
            json!({"update":issue,"values":{"Owner":"Alex","Status":"In progress"}})
        );
        assert_eq!(
            run(&app, "run_query", ready.clone()).await?["value"],
            json!([{"id":issue,"title":"B"}])
        );
        let (a, b) = tokio::join!(
            run(&app, "run_action", claim.clone()),
            run(&app, "run_action", claim)
        );
        assert!(a.is_ok() ^ b.is_ok());
        assert!(
            a.err()
                .or(b.err())
                .unwrap()
                .to_string()
                .contains("Row unavailable")
        );
        assert_eq!(
            run(&app, "run_query", ready.clone()).await?["value"],
            json!([])
        );
        run(&app, "undo", json!({})).await?;
        assert_eq!(
            run(&app, "run_query", ready).await?["value"][0]["id"],
            issue
        );
        Ok(())
    }
}
