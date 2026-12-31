import { shallowRef, type ShallowRef } from 'vue'
import type { Context } from '../../types'
import type { Sample } from './samples'

// The publish dialog spans every page of the authenticated shell. It clears
// this book on sign-out or session expiry. A late file read cannot fill a
// newly created book, even when the same account signs back in.
const books = new WeakMap<Context,ShallowRef<Sample[]>>()

export function useSamples(ctx: Context) {
  let book = books.get(ctx)
  if (!book) {
    book = shallowRef<Sample[]>([])
    books.set(ctx,book)
  }
  return book
}

export function clearSamples(ctx: Context) {
  const book = books.get(ctx)
  if (book) book.value = []
  books.delete(ctx)
}
