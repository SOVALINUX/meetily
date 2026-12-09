-- Title explicitly set by the user. When non-empty it takes precedence over the
-- auto-generated `title` (e.g. the name extracted from the summary).
ALTER TABLE meetings ADD COLUMN user_title TEXT;
