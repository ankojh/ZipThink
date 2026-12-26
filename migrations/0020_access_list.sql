-- The access revocation list outside the database that this database belongs to.
CREATE TABLE access_list (
    one INTEGER NOT NULL PRIMARY KEY CHECK (one = 1),
    list_id TEXT NOT NULL CHECK (length(list_id) = 32)
) STRICT;
