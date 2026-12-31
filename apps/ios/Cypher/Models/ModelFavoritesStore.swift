// Local persistence for starred models in the iOS model picker.
// Backed by UserDefaults so favorites survive relaunches and are easy to
// isolate in unit tests.

import Foundation
import Observation

@MainActor @Observable
final class ModelFavoritesStore {
    static let storageKey = "modelPickerFavorites"
    static let shared = ModelFavoritesStore()

    private let defaults: UserDefaults
    private let key: String
    private(set) var favoriteIds: Set<String>

    init(defaults: UserDefaults = .standard, key: String = ModelFavoritesStore.storageKey) {
        self.defaults = defaults
        self.key = key
        if defaults == .standard, ProcessInfo.processInfo.arguments.contains("-reset-model-favorites") {
            defaults.removeObject(forKey: key)
            favoriteIds = []
        } else {
            favoriteIds = Set(defaults.stringArray(forKey: key) ?? [])
        }
    }

    var isEmpty: Bool { favoriteIds.isEmpty }

    func isFavorite(_ modelId: String) -> Bool {
        favoriteIds.contains(modelId)
    }

    func hasAny(in models: [ModelInfo]) -> Bool {
        models.contains { favoriteIds.contains($0.id) }
    }

    func toggle(_ modelId: String) {
        setFavorite(modelId, !favoriteIds.contains(modelId))
    }

    func setFavorite(_ modelId: String, _ starred: Bool) {
        if starred {
            guard favoriteIds.insert(modelId).inserted else { return }
        } else {
            guard favoriteIds.remove(modelId) != nil else { return }
        }
        persist()
    }

    func clear() {
        guard !favoriteIds.isEmpty else { return }
        favoriteIds.removeAll()
        persist()
    }

    private func persist() {
        defaults.set(favoriteIds.sorted(), forKey: key)
    }
}
