-- The database owner creates these objects. The app can only read and append.
CREATE TABLE changes (
  seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  event uuid UNIQUE NOT NULL,
  item uuid NOT NULL,
  body jsonb NOT NULL CHECK (body ? 'id' AND (body->>'id')::uuid = item)
);
CREATE INDEX latest ON changes (item, seq DESC);
GRANT SELECT, INSERT ON changes TO watchlist;
