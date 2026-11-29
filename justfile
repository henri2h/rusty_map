# Copies the tile build tooling to the server. Server-side state is left alone: downloads
# (work), built tiles (out), the Postgres data dir (pg_data) and secrets (.env).
sync:
	rsync -av --exclude out --exclude work --exclude pg_data --exclude .env tools/tiles/ home:~/app/map
