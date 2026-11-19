const response = http.post(MODEL_ORIGIN + "/release", { body: "{}" })
if (response.status !== 200) throw new Error("Could not release the held model turn")
// RELEASE_COUNT, where a flow sets it, is how many held turns this release must free.
if (typeof RELEASE_COUNT !== "undefined" && json(response.body).count !== Number(RELEASE_COUNT)) {
  throw new Error("Released " + json(response.body).count + " held model turns, expected " + RELEASE_COUNT)
}
