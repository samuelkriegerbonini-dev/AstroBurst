import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ComponentProps, ReactElement, ReactNode } from "react";

vi.mock("react", async (original) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await original()));

import { hooks } from "../../../test/hookRuntime";
import { elementsOf, findElement } from "../../../test/elementTree";
import CropEditor from "../CropEditor";
import type { CropMargins } from "../../../utils/cropRect";

type EditorProps = ComponentProps<typeof CropEditor>;
type Props = Record<string, unknown>;

const editor = (CropEditor as unknown as { type: (props: EditorProps) => ReactNode }).type;
const GRID = { width: 100, height: 80 };
const STORED: CropMargins = { top: 10, bottom: 20, left: 5, right: 7 };

function show(rowOrder: EditorProps["rowOrder"], onChange: EditorProps["onChange"] = vi.fn()): ReactNode {
  return hooks.render<EditorProps>(editor, {
    grid: GRID,
    availableHeight: 300,
    margins: STORED,
    revision: 3,
    imageUrl: "asset://overlay.png",
    previewSize: GRID,
    loading: false,
    previewError: "",
    onChange,
    rowOrder,
  }) as ReactNode;
}

const frameOf = (tree: ReactNode) => findElement<Props>(tree, (el) => el.type === "rect" && el.props.fill === "none") as ReactElement<Props>;
const bodyOf = (tree: ReactNode) => findElement<Props>(tree, (el) => el.type === "rect" && el.props.role === "button" && el.props["aria-roledescription"] !== undefined && el.props.fill === "transparent") as ReactElement<Props>;

function pressArrowUp(tree: ReactNode): void {
  (bodyOf(tree).props.onKeyDown as (event: unknown) => void)({ key: "ArrowUp", shiftKey: false, preventDefault: () => {} });
}

describe("crop editor on the compose wizard preview", () => {
  beforeEach(() => hooks.mount());
  afterEach(() => hooks.mount());

  it("draws the kept rows of a standard image where the mirrored preview shows them: the stored top margin (row 0 side) at the bottom", () => {
    const tree = show("bottom-up");
    const frame = frameOf(tree);
    expect({ y: frame.props.y, height: frame.props.height }).toEqual({ y: 20, height: 50 });
    const img = elementsOf<Props>(tree).find((el) => el.type === "img") as ReactElement<Props>;
    expect((img.props.style as Record<string, unknown>).transform).toBe("scaleY(-1)");
  });

  it("moves the box up on screen with the arrow key and sends back stored margins: fewer rows cut on the row 0 side", () => {
    const onChange = vi.fn();
    pressArrowUp(show("bottom-up", onChange));
    expect(onChange).toHaveBeenCalledWith({ top: 11, bottom: 19, left: 5, right: 7 }, 3);
  });

  it("keeps the 0.9.x box and arrow keys on a ROWORDER = 'TOP-DOWN' file", () => {
    const onChange = vi.fn();
    const tree = show("top-down", onChange);
    expect(frameOf(tree).props.y).toBe(10);
    const img = elementsOf<Props>(tree).find((el) => el.type === "img") as ReactElement<Props>;
    expect((img.props.style as Record<string, unknown>).transform).toBeUndefined();
    pressArrowUp(tree);
    expect(onChange).toHaveBeenCalledWith({ top: 9, bottom: 21, left: 5, right: 7 }, 3);
  });
});
