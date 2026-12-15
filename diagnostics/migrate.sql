-- Chay 1 lan tren Cloudflare D1 dang hoat dong de them cot cau hinh may:
--   npx wrangler d1 execute truongphatdpi-reports --remote --file=migrate.sql
ALTER TABLE events ADD COLUMN cpu TEXT NOT NULL DEFAULT '';
ALTER TABLE events ADD COLUMN gpu TEXT NOT NULL DEFAULT '';
ALTER TABLE events ADD COLUMN ram TEXT NOT NULL DEFAULT '';
ALTER TABLE events ADD COLUMN board TEXT NOT NULL DEFAULT '';
