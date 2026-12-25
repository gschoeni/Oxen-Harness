import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import * as ipc from "../../test/ipcMock";
import { resetAll } from "../../test/utils";
import { PermissionsPage } from "./PermissionsPage";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

beforeEach(resetAll);

it("shows an allowed MCP tool and takes it back", async () => {
  const rules = { mode: null, allow: [], allow_exact: [], allow_tools: [], deny: [] };
  ipc.getPermissions.mockResolvedValue({
    mode: "relaxed",
    global: rules,
    project: { ...rules, allow_tools: ["mcp__oxen__generate"] as never[] },
    project_path: "/tmp/proj",
  });
  render(<PermissionsPage />);
  expect(await screen.findByText("Always allow (MCP tool)")).toBeInTheDocument();
  await userEvent.click(screen.getByLabelText("Remove rule mcp__oxen__generate"));
  expect(ipc.removePermissionRule).toHaveBeenCalledWith(
    "project",
    "allow_tools",
    "mcp__oxen__generate",
  );
});
