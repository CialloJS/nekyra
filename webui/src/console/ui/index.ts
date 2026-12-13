/**
 * 控制台基础组件。全部是「Radix 给行为 + 我们写样式」，
 * 没有一层是成品库的默认皮。
 */

export { cn } from './cn'

export { Alert, type AlertTone } from './Alert'
export { AccountAvatar } from './Avatar'
export { CoreGrid, Reading, SegmentBar } from './Bar'
export { Button, type ButtonProps, type ButtonSize, type ButtonVariant } from './Button'
export { Card, CardBody, CardFoot, CardHeader, CardHint, CardTitle } from './Card'
export { Field, Input, Label, MonoInput, Textarea } from './Field'
export { Switch } from './Switch'
export { Chip, StatusDot, type Tone } from './Status'
export { Tabs, TabsContent, TabsList, TabsTrigger } from './Tabs'
export { Tooltip, TooltipProvider } from './Tooltip'
export {
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from './Dialog'
export { Select, SelectItem } from './Select'
export { Toast, ToastProvider, ToastViewport } from './Toast'
