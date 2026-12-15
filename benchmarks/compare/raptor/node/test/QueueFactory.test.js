import { describe, it } from "node:test";
import { expect } from "./expect.js";
import { QueueFactory } from "../src/raptor/QueueFactory.js";

// Stops A=0 and B=1, routes RouteA=0, RouteB=1 and RouteC=2. Routes A and B serve stop A, B and C serve stop B.
const stopRoutes = Int32Array.of(0, 1, 1, 2);
const stopRoutesBase = Int32Array.of(0, 2);
const stopRoutesCount = Int32Array.of(2, 2);

describe("QueueFactory", () => {
  it("enqueues stops", () => {
    const factory = new QueueFactory(2, stopRoutes, stopRoutesBase, stopRoutesCount, [
      new Map([[0, 1]]),
      new Map([[0, 2], [1, 1]]),
      new Map([[1, 1]])
    ]);

    const actual = factory.getQueue([0, 1]);
    const expected = { 0: 1, 1: 1, 2: 1 };

    expect(Object.fromEntries(actual)).toEqual(expected);
  });

  it("picks the earliest stop on the route", () => {
    const factory = new QueueFactory(2, stopRoutes, stopRoutesBase, stopRoutesCount, [
      new Map([[0, 1]]),
      new Map([[0, 1], [1, 2]]),
      new Map([[1, 1]])
    ]);

    const actual = factory.getQueue([1, 0]);
    const expected = { 0: 1, 1: 1, 2: 1 };

    expect(Object.fromEntries(actual)).toEqual(expected);
  });
});
