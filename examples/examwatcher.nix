# desmonika profiles for the ExamWatcher organisation, from what the
# hand-run queue in ~/ewmut needed: cargo in a Rust 1.100.1 image with the
# desktop app's native libraries, Postgres/Redis/RabbitMQ for the api tests,
# and the desktop workspace under src-tauri. First match wins, so the
# catch-all comes last.
let
  container = {
    image = "localhost/desmonika-examwatcher";
    containerfile = ./examwatcher.Containerfile;
  };
  env = {
    # api's rust-toolchain.toml asks for channel "1.100"; without this rustup
    # would try to download that as a separate toolchain.
    RUSTUP_TOOLCHAIN = "1.100.1";
    # Incremental builds per cargo-mutants build directory, as ~/ewmut ran it.
    CARGO_INCREMENTAL = "1";
  };
  # cargo 1.100.1 sometimes stops reaping its finished rustc children and hangs
  # forever (~/ewmut/watchdog.sh). A build timeout turns that into a TIMEOUT
  # outcome instead of a job that never ends.
  args = [
    "--build-timeout-multiplier"
    "4"
  ];
in
[
  {
    repos = [ "ExamWatcher/api" ];
    inherit container args;
    env = env // {
      DATABASE_URL = "postgres://test:test@127.0.0.1:{postgres}/examwatcher";
      REDIS_URL = "redis://127.0.0.1:{redis}";
      AMQP_URL = "amqp://guest:guest@127.0.0.1:{rabbitmq}/%2f";
    };
    # Test-only databases, removed with the job: the passwords guard nothing.
    services = {
      postgres = {
        image = "docker.io/library/postgres:18-alpine";
        port = 5432;
        env = {
          POSTGRES_USER = "test";
          POSTGRES_PASSWORD = "test";
          POSTGRES_DB = "examwatcher";
        };
        ready = [
          "pg_isready"
          "-U"
          "test"
          "-d"
          "examwatcher"
        ];
      };
      redis = {
        image = "docker.io/library/redis:7-alpine";
        port = 6379;
        ready = [
          "redis-cli"
          "ping"
        ];
      };
      rabbitmq = {
        image = "docker.io/library/rabbitmq:3.12-alpine";
        port = 5672;
        ready = [
          "rabbitmq-diagnostics"
          "-q"
          "ping"
        ];
        # As root the probe would write the Erlang cookie before the server
        # does, owned by root, and the server would then crash on it.
        ready_user = "rabbitmq";
      };
    };
  }
  {
    repos = [ "ExamWatcher/desktop" ];
    dir = "src-tauri";
    inherit container env;
    args = args ++ [ "--workspace" ];
  }
  {
    repos = [ "ExamWatcher/*" ];
    inherit container env args;
  }
]
