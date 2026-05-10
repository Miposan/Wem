import { View, FlatList, TextInput, StyleSheet, ActivityIndicator } from 'react-native'
import { useLocalSearchParams } from 'expo-router'
import { useEffect, useState, useCallback } from 'react'
import { getDocument, updateBlock } from '@/api/client'
import type { BlockNode } from '../../types'

export default function EditorScreen() {
  const { id } = useLocalSearchParams<{ id: string }>()
  const [blocks, setBlocks] = useState<BlockNode[]>([])
  const [loading, setLoading] = useState(true)

  useEffect(() => {
    if (!id) return
    getDocument(id)
      .then((res) => setBlocks(res.blocks))
      .catch(console.error)
      .finally(() => setLoading(false))
  }, [id])

  const handleChange = useCallback(
    (blockId: string, content: string) => {
      setBlocks((prev) =>
        prev.map((b) => (b.id === blockId ? { ...b, content } : b)),
      )
      updateBlock(blockId, { content }).catch(console.error)
    },
    [],
  )

  if (loading) {
    return (
      <View style={styles.center}>
        <ActivityIndicator size="large" />
      </View>
    )
  }

  return (
    <FlatList
      data={blocks}
      keyExtractor={(item) => item.id}
      contentContainerStyle={styles.list}
      renderItem={({ item }) => (
        <TextInput
          style={styles.block}
          value={item.content || ''}
          onChangeText={(text) => handleChange(item.id, text)}
          multiline
          placeholder="输入内容..."
        />
      )}
    />
  )
}

const styles = StyleSheet.create({
  list: { padding: 16 },
  block: {
    fontSize: 16,
    lineHeight: 24,
    paddingVertical: 8,
    borderBottomWidth: StyleSheet.hairlineWidth,
    borderBottomColor: '#f0f0f0',
  },
  center: { flex: 1, justifyContent: 'center', alignItems: 'center' },
})
