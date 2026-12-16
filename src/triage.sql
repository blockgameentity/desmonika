            CREATE TABLE IF NOT EXISTS repos (
                name TEXT PRIMARY KEY, first_seen TEXT NOT NULL, cursor TEXT);
            CREATE TABLE IF NOT EXISTS issues (
                repo TEXT, number INTEGER, updated_at TEXT, embedding BLOB,
                PRIMARY KEY (repo, number));
            CREATE TABLE IF NOT EXISTS processed (
                repo TEXT, number INTEGER, at TEXT, labels TEXT, duplicate_of INTEGER,
                PRIMARY KEY (repo, number));
