      CREATE TABLE IF NOT EXISTS heads(
        repo TEXT PRIMARY KEY, branch TEXT, sha TEXT, pushed TEXT, checked REAL);
      CREATE TABLE IF NOT EXISTS queue(
        repo TEXT, sha TEXT, branch TEXT, queued REAL, status TEXT DEFAULT 'queued',
        PRIMARY KEY(repo,sha));
      CREATE TABLE IF NOT EXISTS runs(
        id TEXT PRIMARY KEY, repo TEXT, sha TEXT, started REAL, finished REAL,
        scope TEXT, status TEXT, missed INTEGER, remaining INTEGER, error TEXT);
CREATE TABLE IF NOT EXISTS packages(
        repo TEXT, manifest TEXT, sha TEXT, tested REAL, PRIMARY KEY(repo,manifest));
CREATE TABLE IF NOT EXISTS cache(
        repo TEXT, tree TEXT, sha TEXT, tested REAL, PRIMARY KEY(repo,tree));
