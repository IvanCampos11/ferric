//! Cloud save history on the web: listing, downloading and restoring
//! snapshots, for the player and for admins.

use rocket::http::Status;

use super::saves::{cloud, download, setup, upload, zip};
use super::{location, TestApp};

fn ids(saves: &serde_json::Value) -> Vec<String> {
    saves["snapshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|snapshot| snapshot["id"].as_str().unwrap().to_string())
        .collect()
}

#[rocket::async_test]
async fn players_restore_an_older_snapshot() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await;
    let pc = app.pair_client("Desk PC").await;
    let (_, s1) = upload(&app, &pc, &game_id, "", &zip("one")).await;
    let s1 = s1["id"].as_str().unwrap().to_string();
    let (_, s2) = upload(&app, &pc, &game_id, &format!("&parent={s1}"), &zip("two")).await;
    let s2 = s2["id"].as_str().unwrap().to_string();
    let (_, s3) = upload(&app, &pc, &game_id, &format!("&parent={s2}"), &zip("three")).await;
    let s3 = s3["id"].as_str().unwrap().to_string();

    let (status, page) = app.get_text("/saves").await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("Game") && page.contains("Desk PC") && page.contains("cloud version"));
    assert!(page.contains(&format!("/saves/{s2}/restore")));
    assert!(
        !page.contains(&format!("/saves/{s3}/restore")),
        "the cloud version has no restore button"
    );

    // Restoring the oldest stores a copy as the new cloud version; the
    // history keeps `keep` (3) snapshots, so the original drops out.
    let response = app.post_form(&format!("/saves/{s1}/restore"), &[]).await;
    assert_eq!(location(&response), "/saves");
    let saves = cloud(&app, &pc, &game_id).await;
    let restored = saves["cloud"]["id"].as_str().unwrap().to_string();
    assert!(![&s1, &s2, &s3].contains(&&restored));
    assert_eq!(ids(&saves), vec![restored.clone(), s3.clone(), s2.clone()]);
    assert_eq!(saves["cloud"]["parent_id"], s3.as_str());
    assert!(saves["cloud"]["device_name"]
        .as_str()
        .unwrap()
        .starts_with("Restored from Desk PC, "));
    let (status, bytes, _) = download(&app, &pc, &restored).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(bytes, zip("one"));

    // A device that synced s3 sees the cloud changed and can upload on top.
    let (status, _) = upload(&app, &pc, &game_id, &format!("&parent={s3}"), &zip("four")).await;
    assert_eq!(status, Status::Conflict);
    let (status, _) = upload(
        &app,
        &pc,
        &game_id,
        &format!("&parent={restored}"),
        &zip("four"),
    )
    .await;
    assert_eq!(status, Status::Created);

    // The cloud version can't be restored onto itself.
    let head = cloud(&app, &pc, &game_id).await["cloud"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let response = app.post_form(&format!("/saves/{head}/restore"), &[]).await;
    assert_eq!(location(&response), "/saves");
    let (_, page) = app.get_text("/saves").await;
    assert!(page.contains("cloud version already"), "{page}");

    // Restoring the same saves twice adds nothing the second time.
    let response = app
        .post_form(&format!("/saves/{restored}/restore"), &[])
        .await;
    assert_eq!(location(&response), "/saves");
    let before = ids(&cloud(&app, &pc, &game_id).await);
    assert_eq!(before[2], restored);
    let response = app
        .post_form(&format!("/saves/{restored}/restore"), &[])
        .await;
    assert_eq!(location(&response), "/saves");
    let (_, page) = app.get_text("/saves").await;
    assert!(page.contains("exactly these saves"), "{page}");
    assert_eq!(ids(&cloud(&app, &pc, &game_id).await), before);
}

#[rocket::async_test]
async fn players_only_see_their_own_history_and_admins_see_everyone() {
    let app = TestApp::new().await;
    let game_id = setup(&app).await; // "player" is an admin
    let admin_pc = app.pair_client("Admin PC").await;
    upload(&app, &admin_pc, &game_id, "", &zip("admin")).await;

    let friend = app.user("friend", false).await;
    app.logout().await;
    app.login("friend").await;
    let (_, page) = app.get_text("/saves").await;
    assert!(page.contains("No cloud saves yet") && !page.contains("Admin PC"));
    let deck = app.pair_client("Steam Deck").await;
    let (_, f1) = upload(&app, &deck, &game_id, "", &zip("f1")).await;
    let f1 = f1["id"].as_str().unwrap().to_string();
    let (_, f2) = upload(&app, &deck, &game_id, &format!("&parent={f1}"), &zip("f2")).await;
    let f2 = f2["id"].as_str().unwrap().to_string();

    // Someone else's snapshots don't exist for a member.
    let admin_snapshot = {
        let pool = &app.pool;
        let id: String = sqlx::query_scalar(
            "SELECT s.id FROM save_snapshots s JOIN users u ON u.id = s.user_id
             WHERE u.username = 'player'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        id
    };
    let (status, _) = app
        .get_text(&format!("/saves/{admin_snapshot}/download"))
        .await;
    assert_eq!(status, Status::NotFound);
    let response = app
        .post_form(&format!("/saves/{admin_snapshot}/restore"), &[])
        .await;
    assert_eq!(response.status(), Status::NotFound);
    let (status, _) = app
        .get_text(&format!("/admin/users/{}/saves", friend.id))
        .await;
    assert_eq!(status, Status::Forbidden);

    // The admin opens the friend's history, downloads and restores.
    app.logout().await;
    app.login("player").await;
    let (_, users) = app.get_text("/admin/users").await;
    assert!(users.contains(&format!("/admin/users/{}/saves", friend.id)));
    let (status, page) = app
        .get_text(&format!("/admin/users/{}/saves", friend.id))
        .await;
    assert_eq!(status, Status::Ok);
    assert!(page.contains("Steam Deck") && !page.contains("Admin PC"));
    let response = app
        .client
        .get(format!("/saves/{f1}/download"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    assert_eq!(response.into_bytes().await.unwrap(), zip("f1"));

    let response = app.post_form(&format!("/saves/{f1}/restore"), &[]).await;
    assert_eq!(
        location(&response),
        format!("/admin/users/{}/saves", friend.id)
    );
    let saves = cloud(&app, &deck, &game_id).await;
    assert_eq!(saves["snapshots"].as_array().unwrap().len(), 3);
    assert_eq!(saves["cloud"]["parent_id"], f2.as_str());
    let (_, bytes, _) = download(&app, &deck, saves["cloud"]["id"].as_str().unwrap()).await;
    assert_eq!(bytes, zip("f1"));
    // The admin's own saves are untouched.
    assert_eq!(
        cloud(&app, &admin_pc, &game_id).await["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (status, _) = app.get_text("/admin/users/nobody/saves").await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn restoring_respects_the_quota() {
    let app = TestApp::with_config(|config| config.saves.quota_mib = 1).await;
    let game_id = setup(&app).await;
    let pc = app.pair_client("Desk PC").await;
    let big = |fill: char| zip(&fill.to_string().repeat(400_000));
    let (status, s1) = upload(&app, &pc, &game_id, "", &big('a')).await;
    assert_eq!(status, Status::Created);
    let s1 = s1["id"].as_str().unwrap().to_string();
    let (status, _) = upload(&app, &pc, &game_id, &format!("&parent={s1}"), &big('b')).await;
    assert_eq!(status, Status::Created);

    // A third 400 KB snapshot would be 1.2 MB, over the 1 MiB quota.
    let response = app.post_form(&format!("/saves/{s1}/restore"), &[]).await;
    assert_eq!(location(&response), "/saves");
    let (_, page) = app.get_text("/saves").await;
    assert!(page.contains("quota"), "{page}");
    assert_eq!(
        cloud(&app, &pc, &game_id).await["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[rocket::async_test]
async fn history_is_hidden_when_cloud_saves_are_off() {
    let app = TestApp::with_config(|config| config.saves.enabled = false).await;
    setup(&app).await;
    let (status, _) = app.get_text("/saves").await;
    assert_eq!(status, Status::NotFound);
}
