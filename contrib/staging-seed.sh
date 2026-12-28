#!/usr/bin/env bash
# Seed a staging instance from a database backup, without letting it keep
# any pointer to the production stores. See docs/STAGING.md.
#
#   contrib/staging-seed.sh <backup .db file> <staging volume or folder>
#
# For a compose volume, find its folder with
#   docker volume inspect ferric-staging_ferric-staging-data
# (the volume name starts with the compose project name) and stop the
# staging container first. Needs the sqlite3 command line tool.
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 <backup.db> <staging data folder>" >&2
  exit 2
fi
backup=$1
target=$2

command -v sqlite3 >/dev/null || { echo "sqlite3 is needed" >&2; exit 1; }
[ -f "$backup" ] || { echo "no such file: $backup" >&2; exit 1; }
[ -d "$target" ] || { echo "no such folder: $target" >&2; exit 1; }
if [ -e "$target/ferric.db" ]; then
  echo "$target/ferric.db already exists; move it away first" >&2
  exit 1
fi

# Work on a copy; the backup itself is not changed.
cp "$backup" "$target/ferric.db"
db="$target/ferric.db"

# Buckets added on the admin page, and the choices that name them (which
# override ferric.toml), live in the database. Drop both so only the stores
# in the staging ferric.toml exist.
sqlite3 "$db" <<'SQL'
DELETE FROM storage_backends;
DELETE FROM settings WHERE key LIKE '%.storage';
SQL

left=$(sqlite3 "$db" "SELECT COUNT(*) FROM storage_backends")
choices=$(sqlite3 "$db" "SELECT COUNT(*) FROM settings WHERE key LIKE '%.storage'")
if [ "$left" != "0" ] || [ "$choices" != "0" ]; then
  echo "storage settings are still in the copied database; not safe to start" >&2
  exit 1
fi

echo "Seeded $db"
echo "Stores in it are gone; staging uses the [[storage]] entries of its own ferric.toml."
echo "The new instance owns the files: chown them to uid 10001 if needed."
