const response = http.post(MODEL_ORIGIN + "/release", { body: "{}" })
if (response.status !== 200) throw new Error("Could not release the held model turn")
