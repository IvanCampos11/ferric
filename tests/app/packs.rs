//! Small files are served in packs; deltas list only changed packs.

use ferric::library::manifest::Layout;
use rocket::http::Status;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{bearer, location, TestApp};

/// Files under 16 bytes are packed, packs hold up to 40 bytes.
fn layout() -> Layout {
    Layout {
        chunk_size: 16,
        pack_threshold: 16,
        pack_size: 40,
    }
}

fn small_file(i: usize, tag: &str) -> Vec<u8> {
    format!("{tag}-small-{i:02}").into_bytes() // 12 bytes for 2-char tags
}

fn write_version(app: &TestApp, name: &str, tag: &str) {
    app.write_file(&format!("Game/{name}/big.bin"), &[7u8; 40]);
    for i in 0..20 {
        app.write_file(
            &format!("Game/{name}/data/{i:02}.txt"),
            &small_file(i, "v1"),
        );
    }
    // The one file that differs between versions.
    app.write_file(&format!("Game/{name}/data/05.txt"), &small_file(5, tag));
}

async fn import(app: &TestApp, game_id: &str, name: &str) -> String {
    let response = app
        .post_form(
            &format!("/admin/games/{game_id}/versions"),
            &[
                ("name", name),
                ("platform", "linux"),
                ("launch_command", "big.bin"),
            ],
        )
        .await;
    assert!(location(&response).starts_with("/admin/games/"));
    let version = ferric::library::list_versions(&app.pool, game_id)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.name == name)
        .unwrap();
    assert_eq!(app.wait_for_manifest(&version.id).await, "ready");
    version.id
}

async fn download_pack(app: &TestApp, token: &str, version: &str, index: usize) -> Vec<u8> {
    let response = app
        .client
        .get(format!("/api/v1/client/versions/{version}/packs/{index}"))
        .header(bearer(token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let hash = response
        .headers()
        .get_one("X-Ferric-Pack-Sha256")
        .unwrap()
        .to_string();
    let size = response.body().preset_size();
    let bytes = response.into_bytes().await.unwrap();
    assert_eq!(size, Some(bytes.len()), "packs have a Content-Length");
    assert_eq!(hex::encode(Sha256::digest(&bytes)), hash);
    bytes
}

#[rocket::async_test]
async fn packs_download_update_and_detect_changes() {
    let app = TestApp::with_layout(layout()).await;
    app.user("admin", true).await;
    app.login("admin").await;
    write_version(&app, "v1", "v1");
    write_version(&app, "v2", "v2");
    let response = app
        .post_form(
            "/admin/games/import",
            &[
                ("library_id", "main"),
                ("folder", "Game"),
                ("title", "Game"),
            ],
        )
        .await;
    let game_id = location(&response)
        .trim_start_matches("/admin/games/")
        .split('?')
        .next()
        .unwrap()
        .to_string();
    let v1 = import(&app, &game_id, "v1").await;
    let v2 = import(&app, &game_id, "v2").await;
    let token = app.pair_client("Desktop").await;

    // Rebuild every packed file of v1 from its pack and compare with disk.
    let (status, body) = app
        .api_get(&format!("/api/v1/client/versions/{v1}/manifest"), &token)
        .await;
    assert_eq!(status, Status::Ok);
    let manifest = &body["manifest"];
    assert_eq!(manifest["format"], 2);
    let files = manifest["files"].as_array().unwrap();
    let packs = manifest["packs"].as_array().unwrap();
    assert!(packs.len() >= 6, "240 bytes in 40-byte packs");
    assert_eq!(files[0]["path"], "big.bin");
    assert_eq!(files[0]["chunks"].as_array().unwrap().len(), 3);

    let mut rebuilt = 0;
    for (index, pack) in packs.iter().enumerate() {
        let bytes = download_pack(&app, &token, &v1, index).await;
        assert_eq!(pack["size"], bytes.len());
        for member in pack["files"].as_array().unwrap() {
            let file: &Value = &files[member.as_u64().unwrap() as usize];
            let offset = file["pack"]["offset"].as_u64().unwrap() as usize;
            let size = file["size"].as_u64().unwrap() as usize;
            let content = &bytes[offset..offset + size];
            let path = file["path"].as_str().unwrap();
            let on_disk = std::fs::read(app.library_path().join("Game/v1").join(path)).unwrap();
            assert_eq!(content, on_disk.as_slice(), "{path}");
            assert_eq!(file["pack"]["sha256"], hex::encode(Sha256::digest(content)));
            rebuilt += 1;
        }
    }
    assert_eq!(rebuilt, 20);

    // Packed files have no chunk URLs.
    let (status, _) = app
        .api_get(
            &format!("/api/v1/client/versions/{v1}/files/1/chunks/0"),
            &token,
        )
        .await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = app
        .api_get(
            &format!("/api/v1/client/versions/{v1}/packs/{}", packs.len()),
            &token,
        )
        .await;
    assert_eq!(status, Status::NotFound);

    // v1 -> v2 changed one small file: one pack, nothing else.
    let (status, delta) = app
        .api_get(
            &format!("/api/v1/client/versions/{v2}/delta?from={v1}"),
            &token,
        )
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(delta["files"].as_array().unwrap().len(), 0);
    assert_eq!(delta["removed"].as_array().unwrap().len(), 0);
    let changed = delta["packs"].as_array().unwrap();
    assert_eq!(changed.len(), 1, "{delta}");
    let (_, body) = app
        .api_get(&format!("/api/v1/client/versions/{v2}/manifest"), &token)
        .await;
    let v2_manifest = &body["manifest"];
    let v2_pack = &v2_manifest["packs"][changed[0].as_u64().unwrap() as usize];
    assert_eq!(delta["download_bytes"], v2_pack["size"]);
    let members: Vec<&str> = v2_pack["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            v2_manifest["files"][i.as_u64().unwrap() as usize]["path"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert!(members.contains(&"data/05.txt"), "{members:?}");

    // A packed file that changed size on disk is a conflict, not bad bytes.
    app.write_file("Game/v1/data/00.txt", b"much longer than before");
    let pack_of_00 = files.iter().find(|f| f["path"] == "data/00.txt").unwrap()["pack"]["index"]
        .as_u64()
        .unwrap();
    let (status, _) = app
        .api_get(
            &format!("/api/v1/client/versions/{v1}/packs/{pack_of_00}"),
            &token,
        )
        .await;
    assert_eq!(status, Status::Conflict);
}
