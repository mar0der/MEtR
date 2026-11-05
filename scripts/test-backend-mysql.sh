#!/usr/bin/env bash
# Run the backend test suite against a throwaway MySQL 8.4 container (production
# runs MySQL; the default SQLite run hides MySQL-only SQL errors such as reserved
# words used as aliases). Usage: scripts/test-backend-mysql.sh [phpunit args...]
# Needs docker and `composer install` done in sync-server/backend.
set -euo pipefail
cd "$(dirname "$0")/../sync-server/backend"
net=metr-test-net-$$
db=metr-test-mysql-$$
cleanup() { docker rm -f "$db" >/dev/null 2>&1 || true; docker network rm "$net" >/dev/null 2>&1 || true; }
trap cleanup EXIT
docker network create "$net" >/dev/null
docker run -d --name "$db" --network "$net" -e MYSQL_ROOT_PASSWORD=test -e MYSQL_DATABASE=metr_test mysql:8.4 >/dev/null
for _ in $(seq 1 60); do
  docker exec "$db" mysql -uroot -ptest -e 'SELECT 1' metr_test >/dev/null 2>&1 && break
  sleep 2
done
docker run --rm --network "$net" -v "$PWD:/app" -w /app \
  -e CACHE_STORE=array -e DB_CONNECTION=mysql -e DB_HOST="$db" -e DB_DATABASE=metr_test \
  -e DB_USERNAME=root -e DB_PASSWORD=test \
  php:8.4-cli sh -c 'docker-php-ext-install pdo_mysql >/dev/null 2>&1 && php vendor/bin/phpunit "$@"' phpunit "$@"
