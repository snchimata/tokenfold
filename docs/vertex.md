# Route native Vertex AI generation

Configure a trusted route for each Google Cloud project and location you serve.
For example, keep the usual default upstream and add a regional Vertex route:

```sh
tokenfold-proxy --upstream https://api.openai.com \
  --route '/v1/projects/example-project/locations/us-central1=vertex'
```

Use the proxy address in place of the Vertex service origin in your client.
Keep the full Vertex resource path, for example
`/v1/projects/example-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent`.
`streamGenerateContent` accepts either no query string or `?alt=sse`; the
non-streaming operation accepts no query string. Both require POST. The route
supports a standard Cloud project ID or a numeric project number.

The proxy derives the HTTPS origin once at startup: `global` uses
`aiplatform.googleapis.com`; a standard region such as `us-central1` uses
`us-central1-aiplatform.googleapis.com`. Choose a location where Google offers
your model, and verify any data residency requirements separately. Requests
selected for a Vertex route must match its exact project and location, including
when the route is selected by name. Other routes and the default upstream keep
their ordinary behavior. For the host and location details, see [Google Cloud's
Vertex endpoint documentation](https://docs.cloud.google.com/gemini/platform/resources/locations).

This supports the `v1` first-party publisher generation routes only. It doesn't
cover express mode, `v1beta1`, custom endpoints, partner models, native token
counting, API keys in URLs, or the separate `us` and `eu` multi-region origins.
Tokenfold does not acquire or refresh credentials; provide your normal Vertex
bearer token through your client or trusted operator configuration.

The route shares [Gemini's rewrite and replay safeguards](configuration.md#gemini-native-forwarding).
Native JSON and one-line SSE usage responses are read without modifying their
bytes. JSON-array streams can pass through but do not contribute streamed usage
accounting. Route and adapter checks run locally; they do not verify IAM,
provider availability, live responses, or cache hits.
