import { twMerge } from "tailwind-merge";
import { expect, it } from "vitest";
import { badgeVariants } from "../components/ui/badge";
import { buttonVariants } from "../components/ui/button";
import { cn } from "./utils";

it("preserves class precedence for the dashboard's styled controls", () => {
  const classes = [
    buttonVariants({ variant: "ghost", className: "justify-start" }),
    buttonVariants({ variant: "link", className: "h-auto min-h-8 whitespace-normal" }),
    buttonVariants({ variant: "destructive", size: "xs" }),
    badgeVariants({ variant: "outline" }),
    badgeVariants({ variant: "destructive" }),
    "flex min-w-0 flex-col gap-1.5 border-b pb-3 text-left border-b-0 pb-0",
  ];

  for (const value of classes) {
    expect(cn(value)).toBe(twMerge(value));
  }
});
