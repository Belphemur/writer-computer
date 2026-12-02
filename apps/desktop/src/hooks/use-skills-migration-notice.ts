import { useEffect } from "react";
import { followSkillsMigration } from "@/lib/managed-skills";

/** The one notice per vault when Writer takes its old skill copies out (ADR 2026-12-01). */
export function useSkillsMigrationNotice() {
  useEffect(() => followSkillsMigration(), []);
}
