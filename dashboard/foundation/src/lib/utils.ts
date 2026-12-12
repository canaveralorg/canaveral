import { clsx } from "clsx";
import type { ClassValue } from "clsx";
import { createTailwindMerge, validators } from "tailwind-merge";

const {
  isAny, isArbitraryLength, isArbitraryValue, isArbitraryVariable, isArbitraryVariableLength,
  isFraction, isNumber, isTshirtSize,
} = validators;
const spacing = ["px", isNumber, isArbitraryValue, isArbitraryVariable];
const dimension = ["auto", "full", "min", "max", "fit", "dvw", "dvh", "lvw", "lvh", "svw", "svh", isFraction, ...spacing];
const borderOrRingWidth = ["", isNumber, isArbitraryLength, isArbitraryVariableLength];

// Only the utility families that overlap in the dashboard's private UI primitives
// need conflict resolution. Other utilities pass through the merge untouched.
const merge = createTailwindMerge(() => ({
  cacheSize: 500,
  theme: {},
  classGroups: {
    gap: [{ gap: spacing }],
    justify: [{ justify: ["start", "end", "center", "between", "around", "evenly", "stretch", "baseline", "center-safe", "end-safe", "normal"] }],
    whitespace: [{ whitespace: ["normal", "nowrap", "pre", "pre-line", "pre-wrap", "break-spaces"] }],
    size: [{ size: dimension }],
    width: [{ w: ["screen", isTshirtSize, ...dimension] }],
    height: [{ h: ["screen", "lh", ...dimension] }],
    radius: [{ rounded: ["", "none", "full", isTshirtSize, isArbitraryValue, isArbitraryVariable] }],
    bottomPadding: [{ pb: spacing }],
    borderWidth: [{ border: borderOrRingWidth }],
    bottomBorderWidth: [{ "border-b": borderOrRingWidth }],
    borderColor: [{ border: [isAny] }],
    ringWidth: [{ ring: borderOrRingWidth }],
    ringColor: [{ ring: [isAny] }],
    textAlignment: [{ text: ["left", "center", "right", "justify", "start", "end"] }],
    fontSize: [{ text: ["base", isTshirtSize, isArbitraryLength, isArbitraryVariableLength] }],
    textColor: [{ text: [isAny] }],
    lineHeight: [{ leading: ["none", ...spacing] }],
  },
  conflictingClassGroups: { size: ["width", "height"], fontSize: ["lineHeight"] },
  conflictingClassGroupModifiers: { fontSize: ["lineHeight"] },
  orderSensitiveModifiers: ["*", "**", "after", "backdrop", "before", "details-content", "file",
    "first-letter", "first-line", "marker", "placeholder", "selection"],
}));

export function cn(...inputs: ClassValue[]) {
  return merge(clsx(inputs));
}
