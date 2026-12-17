# Client API fixtures

One sample response for each JSON endpoint of the client API
(`/api/v1/client/...`), written by the server's own handlers in
`tests/app/fixtures.rs`. Ids, tokens, pairing codes, timestamps and the server
version are replaced with fixed values of the same shape; ids stay consistent
between files (the game in `library.json` is the one in `playtime.json`).

The test fails when a response no longer matches its file, so shape changes
show up in review. Ferric Desktop's CI deserializes every file here to catch
server/client drift before a release.

After an intended change, regenerate and commit:

```sh
FERRIC_UPDATE_FIXTURES=1 cargo test --test app fixtures
```

Rules for changes (see docs/client-api.md):

- Adding a field is fine; clients ignore fields they don't know.
- Removing or renaming a field, or changing its type, breaks released
  clients. Don't, or gate it behind a new API version.
