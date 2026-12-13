-- A replacement can reuse mission revision 1. An UPSERT updates the parent
-- in place, so ON DELETE CASCADE alone does not detach the old document.
-- Managed creation writes its own attachment after replacing the Goal.
CREATE TRIGGER unlink_replaced_goal_document
AFTER UPDATE OF goal_id ON thread_goals
WHEN OLD.goal_id <> NEW.goal_id
BEGIN
    DELETE FROM thread_goal_documents WHERE thread_id = OLD.thread_id;
END;
