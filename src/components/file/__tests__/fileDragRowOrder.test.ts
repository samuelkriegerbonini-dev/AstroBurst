import { afterEach, describe, expect, it, vi } from "vitest";
import { isValidElement, type ComponentProps, type ReactElement, type ReactNode } from "react";

vi.mock("react", async (importOriginal) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));

import { hooks } from "../../../test/hookRuntime";
import MetadataFileList, { type MetadataFile } from "../MetadataFileList";

type ListProps = ComponentProps<typeof MetadataFileList>;
type AnyProps = Record<string, unknown> & { children?: ReactNode };
type DragStub = { dataTransfer: { setData: (kind: string, value: string) => void; effectAllowed: string } };

const listView = (MetadataFileList as unknown as { type: (props: ListProps) => ReactNode }).type;

function elements(node: ReactNode): ReactElement<AnyProps>[] {
  if (Array.isArray(node)) return node.flatMap(elements);
  if (!isValidElement<AnyProps>(node)) return [];
  return [node, ...elements(node.props.children)];
}

function draggedPayload(file: MetadataFile): Record<string, unknown> {
  const list = hooks.render(listView, { files: [file], selectedId: null, onSelect: () => {} }) as ReactNode;
  const item = elements(list).find((el) => (el.props as { file?: MetadataFile }).file === file);
  if (!item) throw new Error("no row for the file");
  const itemType = item.type as { type?: (props: AnyProps) => ReactNode } & ((props: AnyProps) => ReactNode);
  hooks.mount();
  const row = hooks.render(itemType.type ?? itemType, item.props) as ReactNode;
  const draggable = elements(row).find((el) => typeof el.props.onDragStart === "function");
  if (!draggable) throw new Error("the row cannot be dragged");
  const sent = new Map<string, string>();
  const event: DragStub = { dataTransfer: { setData: (kind, value) => sent.set(kind, value), effectAllowed: "" } };
  (draggable.props.onDragStart as (e: DragStub) => void)(event);
  return JSON.parse(sent.get("application/astroburst-file") ?? "{}") as Record<string, unknown>;
}

afterEach(() => hooks.mount());

describe("dragging a file from Files", () => {
  it("carries the row order of the file, so a mapper slot shows its thumbnail the way the list does", () => {
    const file: MetadataFile = { id: "f1", name: "m31_topdown.fits", path: "C:/m31/m31_topdown.fits", size: 1, status: "done", previewUrl: "asset://m31.png", rowOrder: "top-down" };
    expect(draggedPayload(file)).toMatchObject({ id: "f1", path: "C:/m31/m31_topdown.fits", rowOrder: "top-down" });
  });
});
