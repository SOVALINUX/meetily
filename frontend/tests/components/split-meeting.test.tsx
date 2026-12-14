import React from 'react';
import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { TooltipProvider } from '../../src/components/ui/tooltip';
import { ConfirmationModal } from '../../src/components/ConfirmationModel/confirmation-modal';

const statusBar = { ...await import('../../src/components/RecordingStatusBar') };
afterAll(() => { mock.module('../../src/components/RecordingStatusBar', () => statusBar); });
mock.module('../../src/components/RecordingStatusBar', () => ({ RecordingStatusBar: () => null }));
const { VirtualizedTranscriptView } = await import('../../src/components/VirtualizedTranscriptView');

const view = (props: Partial<React.ComponentProps<typeof VirtualizedTranscriptView>>) => (
  <TooltipProvider><VirtualizedTranscriptView segments={segments} {...props} /></TooltipProvider>
);
const segments = [0, 1, 2].map(i => ({ id: `s${i}`, timestamp: i * 10, text: `text ${i}` }));
let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});

const splitButtons = () => renderer!.root.findAll(n => n.type === 'button' && n.props['aria-label'] === 'Split meeting here');

test('every segment except the first offers a split action that reports its id', async () => {
  const onSplit = mock((_id: string) => {});
  await act(async () => { renderer = create(view({ onSplitSegment: onSplit })); });
  const buttons = splitButtons();
  expect(buttons).toHaveLength(2);
  await act(async () => buttons[1].props.onClick());
  expect(onSplit).toHaveBeenCalledWith('s2');
});

test('split action is disabled when splitDisabled and absent while recording', async () => {
  await act(async () => { renderer = create(view({ onSplitSegment: () => {}, splitDisabled: true })); });
  expect(splitButtons().every(b => b.props.disabled)).toBe(true);
  await act(async () => renderer!.update(view({ onSplitSegment: () => {}, isRecording: true })));
  expect(splitButtons()).toHaveLength(0);
});

test('confirmation modal shows custom title and label and wires both buttons', async () => {
  const onConfirm = mock(() => {});
  const onCancel = mock(() => {});
  await act(async () => {
    renderer = create(<ConfirmationModal isOpen title="Split meeting" confirmLabel="Split" text="Summary will be reset" onConfirm={onConfirm} onCancel={onCancel} />);
  });
  const buttons = renderer!.root.findAllByType('button');
  expect(buttons.map(b => b.children.join(''))).toEqual(['Cancel', 'Split']);
  await act(async () => buttons[1].props.onClick());
  await act(async () => buttons[0].props.onClick());
  expect(onConfirm).toHaveBeenCalledTimes(1);
  expect(onCancel).toHaveBeenCalledTimes(1);
});
