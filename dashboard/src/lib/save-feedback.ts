import { toast } from 'sonner'
import { ApiError } from '@/api/types'

export function notifySaved(description?: string): void {
  toast.success('Saved', { description })
}

export function notifySaveError(error: unknown): void {
  // API and upstream messages can contain submitted credentials or host details.
  // Only use the status; never interpolate the message or the request payload.
  const status = error instanceof ApiError ? error.status : undefined
  const description =
    status === 401 ? 'Check your sign-in and credentials, then try again' :
    status === 403 ? 'Check your credentials and that your account can make this change' :
    status === 409 ? 'Check the current settings before trying again' :
    status === 429 ? 'Wait a moment, then try again' :
    status === 0 ? 'Could not reach the router. Check your connection and whether the change was applied before retrying' :
    status !== undefined && status >= 400 && status < 500 ? 'Check the values you entered, then try again' :
    'Could not confirm the change. Check the current settings before retrying'
  toast.error('Error', { description, duration: 8000 })
}
