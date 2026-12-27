// pramanam-apple: Apple's on-device language model (Foundation Models), for reading and Ask.
//
// Usage:
//   pramanam-apple status   prints {"available": true, "contextSize": 4096, "os": "26.6"}
//                           or {"available": false, "reason": "appleIntelligenceNotEnabled", ...}
//   pramanam-apple run      reads one request on stdin:
//                             {"instructions": "...", "prompt": "...", "schema": {JSON Schema}?}
//                           prints {"text": "..."} (no schema) or {"json": "..."} (with schema),
//                           or {"error": "context" | "guardrail" | "unavailable" | "language" |
//                           "schema" | "other", "message": "..."}.
//
// The schema is turned into guided generation, so the model can only produce JSON of that shape.
// Supported: objects, arrays, strings (with enum), numbers, integers, booleans, and nullable
// types (["string", "null"]): every property is required, and a nullable value the model did not
// find comes back as "" (the engine turns it into null). Everything runs on this Mac;
// nothing is written to disk and nothing leaves the machine.

import Foundation
import FoundationModels

// End with the app that started this helper, even if it quits or crashes mid-request.
let parent = getppid()
let parentWatch = DispatchSource.makeProcessSource(identifier: parent, eventMask: .exit, queue: .global())
parentWatch.setEventHandler { exit(0) }
parentWatch.resume()
if getppid() != parent { exit(0) }

func emit(_ obj: [String: Any]) -> Never {
    let data = try! JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys])
    FileHandle.standardOutput.write(data)
    exit(0)
}

func failure(_ kind: String, _ message: String) -> Never {
    emit(["error": kind, "message": message])
}

let os = ProcessInfo.processInfo.operatingSystemVersion
let osVersion = "\(os.majorVersion).\(os.minorVersion)"
let model = SystemLanguageModel.default

func contextSize() -> Int {
    if #available(macOS 26.4, *) { return model.contextSize }
    return 4096
}

func reasonText(_ r: SystemLanguageModel.Availability.UnavailableReason) -> String {
    switch r {
    case .deviceNotEligible: return "deviceNotEligible"
    case .appleIntelligenceNotEnabled: return "appleIntelligenceNotEnabled"
    case .modelNotReady: return "modelNotReady"
    @unknown default: return "unknown"
    }
}

// MARK: JSON Schema → guided generation

struct SchemaError: Error { let message: String }

func convert(_ s: [String: Any], name: String, inRow: Bool = false) throws -> DynamicGenerationSchema {
    var type = s["type"] as? String
    if let types = s["type"] as? [String] { type = types.first { $0 != "null" } }
    let about = s["description"] as? String
    switch type {
    case "object":
        let props = s["properties"] as? [String: Any] ?? [:]
        var properties: [DynamicGenerationSchema.Property] = []
        for key in props.keys.sorted() {
            guard let p = props[key] as? [String: Any] else { continue }
            let nullable = (p["type"] as? [String])?.contains("null") ?? false
            properties.append(DynamicGenerationSchema.Property(
                name: key,
                description: p["description"] as? String,
                schema: try convert(p, name: "\(name)_\(key)", inRow: inRow),
                // About the document, every property is asked for: a model free to skip one does,
                // and files the value somewhere else ("" means not printed; the engine maps it to
                // null). In table rows a nullable value may be left out: asked for a balance a
                // statement does not print, the model makes one up.
                isOptional: inRow && nullable))
        }
        return DynamicGenerationSchema(name: name, description: about, properties: properties)
    case "array":
        let items = s["items"] as? [String: Any] ?? ["type": "string"]
        // The ceiling stops a model that starts repeating an entry.
        return DynamicGenerationSchema(
            arrayOf: try convert(items, name: "\(name)_item", inRow: true),
            maximumElements: s["maxItems"] as? Int)
    case "string":
        if let choices = s["enum"] as? [String], !choices.isEmpty {
            return DynamicGenerationSchema(name: name, description: about, anyOf: choices)
        }
        return DynamicGenerationSchema(type: String.self)
    case "number":
        return DynamicGenerationSchema(type: Double.self)
    case "integer":
        return DynamicGenerationSchema(type: Int.self)
    case "boolean":
        return DynamicGenerationSchema(type: Bool.self)
    default:
        throw SchemaError(message: "unsupported schema type at \(name): \(String(describing: s["type"]))")
    }
}

// MARK: main

let args = CommandLine.arguments
guard args.count == 2 else { failure("other", "usage: pramanam-apple status | run") }

switch model.availability {
case .available:
    if args[1] == "status" {
        emit(["available": true, "contextSize": contextSize(), "os": osVersion])
    }
case .unavailable(let r):
    if args[1] == "status" {
        emit(["available": false, "reason": reasonText(r), "os": osVersion])
    }
    failure("unavailable", reasonText(r))
}
guard args[1] == "run" else { failure("other", "usage: pramanam-apple status | run") }

let input = FileHandle.standardInput.readDataToEndOfFile()
guard let req = (try? JSONSerialization.jsonObject(with: input)) as? [String: Any],
      let prompt = req["prompt"] as? String
else { failure("other", "the request is not JSON with a prompt") }
let instructions = req["instructions"] as? String ?? ""

let session = LanguageModelSession(model: model, instructions: instructions)
let options = GenerationOptions(sampling: .greedy)
do {
    if let schema = req["schema"] as? [String: Any] {
        let root: DynamicGenerationSchema
        do { root = try convert(schema, name: "Reading") } catch let e as SchemaError {
            failure("schema", e.message)
        }
        let generation = try GenerationSchema(root: root, dependencies: [])
        let r = try await session.respond(to: prompt, schema: generation, options: options)
        emit(["json": r.content.jsonString])
    } else {
        let r = try await session.respond(to: prompt, options: options)
        emit(["text": r.content])
    }
} catch let e as LanguageModelSession.GenerationError {
    switch e {
    case .exceededContextWindowSize: failure("context", "the text is longer than the model can take (\(contextSize()) tokens)")
    case .guardrailViolation: failure("guardrail", "Apple's safety guardrails declined this text")
    case .assetsUnavailable: failure("unavailable", "the model is not ready")
    case .unsupportedLanguageOrLocale: failure("language", "the model does not read this language")
    default: failure("other", "\(e)")
    }
} catch {
    failure("other", "\(error)")
}
