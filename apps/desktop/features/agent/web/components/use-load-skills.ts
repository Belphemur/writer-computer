import { useEffect } from "react";
import { loadAgentSkills } from "@features/agent/web/hooks/agent-api";

/** Reads the skills on disk when a chat's composer mounts (and when its project changes), so the
 *  Skills chip and the first `/` already have them. The `/` menu refreshes them again on open. */
export function useLoadSkillsOnMount(projectPath: string | null, backendId: string) {
  useEffect(() => {
    void loadAgentSkills(projectPath, backendId);
  }, [projectPath, backendId]);
}
